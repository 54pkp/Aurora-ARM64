//! System, network, Bluetooth, audio and recording settings.
use super::*;
use audio_mixer::{
    SettingsAudioEdit, SettingsAudioKind, SettingsAudioNode, SettingsAudioRequest,
    SettingsAudioSnapshot, SettingsAudioTarget, SettingsRoutePolicy,
};
use audio_mixer::SettingsAudioServer;

mod update_channels;
pub(super) use update_channels::{cache_status_label, consume_os_check_back, show_os_check_failure, OS_CHECK_ROW, OS_REVIEW_ROW};
#[cfg(test)]
pub(super) use update_channels::os_review_render_fixture;
#[cfg(any(test, target_os = "linux"))]
mod game_input_use;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AudioVisitKey {
    page_epoch: u64,
    viewport: egui::ViewportId,
    owner: Option<model::SteamId>,
    login: u64,
}

impl AudioVisitKey {
    fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Self {
        Self {
            page_epoch: bp.page_focus_epoch,
            viewport: ctx.viewport_id(),
            owner: crate::bigpicture::identity::viewer(&f.app.state),
            login: f.app.qam_identity_epochs().0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AudioTicket {
    visit: u64,
    request: u64,
    started_at: Instant,
    // Observation generation at graph issuance, not a new lease at repaint.
    output_generation: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AudioRouteIdentity {
    server: SettingsAudioServer,
    names: [Option<String>; 2],
    defaults: [Option<SettingsAudioTarget>; 2],
}

#[derive(Clone, Debug)]
struct AudioGraph {
    verified: SettingsAudioSnapshot,
    routes: AudioRouteIdentity,
    // Strict same-response output port identities, not inferred from names
    // or reused Pulse indices. Absence means the port is unproved.
    output_ports: Vec<(SettingsAudioTarget,Option<String>)>,
    output_epoch: Option<u64>,
    bt_cards: Vec<audio_mixer::BluetoothAudioCardInfo>,
}

impl AudioGraph {
    // Per-write readback boundary: Ok(false) may converge on a later sample;
    // Err permanently retires this receipt without issuing or undoing a command.
    #[cfg(any(test, target_os = "linux"))]
    fn observe_device_receipt(&self, after: &Self, request: &SettingsAudioRequest,
        fence: &mut audio_mixer::SettingsDeviceReceiptFence) -> Result<bool, ()> {
        let stable = self.routes.server == after.routes.server && match
            (SettingsRoutePolicy::index(request.target.kind), &request.edit) {
            (Some(_), SettingsAudioEdit::Gain { .. } | SettingsAudioEdit::Mute { .. }) =>
                self.routes == after.routes,
            (Some(i), SettingsAudioEdit::Route { .. } | SettingsAudioEdit::Pin { .. }
                | SettingsAudioEdit::FollowDefault { .. }) =>
                self.routes.defaults[1-i] == after.routes.defaults[1-i]
                    && self.routes.names[1-i] == after.routes.names[1-i],
            _ => true, // Stream and card/profile retain their own confirmation contracts.
        };
        if !fence.observe(request, &self.verified, &after.verified, stable) { return Err(()); }
        Ok(request.confirmed(&after.verified) && self.routes.confirms(&after.routes, request))
    }

    fn output_port(&self, target:&SettingsAudioTarget)->Option<&Option<String>> {
        let mut matches=self.output_ports.iter().filter(|(id,_)|id==target);
        let (_,port)=matches.next()?;
        matches.next().is_none().then_some(port)
    }
}

#[derive(Clone, Debug)]
struct SettingsOutputWriteGuard {
    epoch:u64,
    lease:std::sync::Arc<std::sync::atomic::AtomicBool>,
    current:SettingsAudioTarget,
    current_port:Option<String>,
    requested:SettingsAudioTarget,
    requested_port:Option<String>,
}

impl SettingsOutputWriteGuard {
    fn epoch_current(&self)->bool {
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {self.lease.load(std::sync::atomic::Ordering::Acquire)
            && super::super::system::Controls::settings_output_epoch()==self.epoch}
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        {false}
    }

    fn matches_graph(&self, graph:&AudioGraph) -> bool {
        self.epoch_current() && graph.output_epoch==Some(self.epoch)
            && graph.verified.current(SettingsAudioKind::Output)
                .is_some_and(|node|node.target==self.current)
            && graph.output_port(&self.current)==Some(&self.current_port)
            && graph.output_port(&self.requested)==Some(&self.requested_port)
    }

    fn matches_requested(&self, graph:&AudioGraph)->bool {
        // After issuing the one write, a normal route change may have
        // retired the old managed lease. Verify exact readback instead of
        // undoing or misreporting a command already sent.
        graph.output_port(&self.requested)==Some(&self.requested_port)
    }

    #[cfg(target_os="linux")]
    fn matches_raw(&self, raw:&str)->bool {
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {
            use super::super::system::Controls;
            self.epoch_current()
                && Controls::settings_output_port(raw,&self.current)==Some(self.current_port.clone())
                && Controls::settings_output_port(raw,&self.requested)==Some(self.requested_port.clone())
        }
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        {let _=raw;false}
    }
}

#[derive(Clone, Debug)]
struct SampledAudio {
    observed_at: Instant,
    graph: AudioGraph,
}

#[derive(Debug)]
struct AudioProbeSnapshot {
    ticket: AudioTicket,
    observed_at: Instant,
    graph: Option<AudioGraph>,
    edit: Option<AudioEditOutcome>,
    invalidates: bool,
    game_ceiling: Option<u8>,
}


#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
#[derive(Clone)]
pub(in crate::bigpicture) struct GameAudioChoice {
    pub key: String,
    pub label: String,
    pub selected: bool,
    pub current: bool,
    pub enabled: bool,
    ticket: AudioTicket,
    request: SettingsAudioRequest,
}
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl GameAudioChoice {
    pub fn stamp(&self) -> (u64,u64) { (self.ticket.visit,self.ticket.request) }
    pub fn same_choice(&self, other:&Self) -> bool {
        self.ticket==other.ticket && self.key==other.key
            && self.request.target==other.request.target && self.request.edit==other.request.edit
    }
}
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn game_audio_choices(snap:&SettingsAudioSnapshot,kind:SettingsAudioKind,ticket:AudioTicket,ceiling:u8,
    managed_ready:bool,fallback:&str)->Option<Vec<GameAudioChoice>> {
    let current=snap.current(kind)?;
    let policy=snap.policy.as_ref()?;
    let index=SettingsRoutePolicy::index(kind)?;
    let ready=managed_ready&&policy.includes(&current.target)
        &&(kind!=SettingsAudioKind::Input||snap.captures_idle==Some(true));
    let label=|node:&SettingsAudioNode|super::super::quick_access::qam_friendly_output_label(&node.label,fallback);
    let current_label=label(current);
        let configured=policy.configured[index].as_deref();
        let mut choices=Vec::new();
        let follow=SettingsAudioRequest {target:current.target.clone(),edit:SettingsAudioEdit::FollowDefault {
            policy:policy.clone(),ceiling,input_mute:current.mute}};
        choices.push(GameAudioChoice{key:"route:default".into(),label:format!("{} ({})",t!("Default"),current_label),
            selected:configured.is_none(),current:false,enabled:ready && configured.is_some()
                && follow.clear_default_if_fresh(snap).is_some(),ticket,request:follow});
        let mut nodes=snap.nodes.iter().filter(|n|n.target.kind==kind && n.target.serial>0
            && !n.target.name.is_empty()&&policy.includes(&n.target)).collect::<Vec<_>>();
        nodes.sort_by_key(|n|n.target.menu_key());
        if nodes.windows(2).any(|pair|pair[0].target.menu_key()==pair[1].target.menu_key()){
            return None;
        }
        let labels=nodes.iter().map(|node|label(node)).collect::<Vec<_>>();
        for (i,node) in nodes.iter().enumerate() {
            let duplicate=labels.iter().filter(|name|name.as_str()==labels[i].as_str()).count()>1;
            let ordinal=duplicate.then(||labels[..=i].iter().filter(|name|name.as_str()==labels[i].as_str()).count());
            let selected=configured==Some(node.target.name.as_str());
            let request=SettingsAudioRequest{target:node.target.clone(),edit:SettingsAudioEdit::Pin{
                previous:Some(current.target.clone()),policy:policy.clone(),ceiling,input_mute:node.mute}};
            choices.push(GameAudioChoice{key:node.target.menu_key(),label:audio_route_display(&labels[i],ordinal),
                selected,current:node.target==current.target,
                enabled:ready && !selected && request.command_if_fresh(snap).is_some(),
                ticket,request});
        }
    if kind == SettingsAudioKind::Input
        && let Some(label) = choices.iter().find(|row| row.current).map(|row| row.label.clone())
    {
        choices[0].label = format!("{} ({label})", t!("Default"));
    }
    Some(choices)
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
pub(in crate::bigpicture) struct GameAudioView {
    pub choices: Vec<GameAudioChoice>,
    pub current: String,
    pub reason: &'static str,
}
#[cfg(all(target_os="linux",target_arch="aarch64"))]
#[derive(Default)]
pub(in crate::bigpicture) struct GameAudioReadback {
    input_idle: game_input_use::IdleInterval,
    readback: SettingsAudioReadback,
    invocation: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}
#[cfg(all(target_os="linux",target_arch="aarch64"))]
impl GameAudioReadback {
    pub fn begin(&mut self, invocation:std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.retire();
        self.invocation=Some(invocation);
    }
    pub fn retire(&mut self) {
        self.input_idle.revoke();
        self.readback.retire();
        self.invocation=None;
    }
    fn live(&self)->bool {
        self.invocation.as_ref().is_some_and(|lease|lease.load(std::sync::atomic::Ordering::Acquire))
    }
    // This is deliberately not a Settings page visit. Only the contained,
    // independently admitted QAM child can hold this readback and its lease.
    pub fn view(&mut self,bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,
        direction: super::super::steam_ui::qam::quick_settings::AudioDirection)->GameAudioView {
        use super::super::steam_ui::qam::quick_settings::AudioDirection;
        use std::sync::atomic::Ordering;
        let empty=|reason|GameAudioView { choices:Vec::new(),current:t!("Unknown").into(),reason };
        if !self.live() || !bp.in_game_normal_play() || f.app.demo || f.app.exiting {
            self.retire();return empty(t!("Unavailable"));
        }
        let game_input = direction == AudioDirection::Input;
        if game_input {
            self.input_idle.observe(f.app.state.voice.call.is_some(), f.app.state.voice_call_scope.is_some(),
                recording::RecordingManager::qam_input_route_idle());
        }
        let now=Instant::now();
        self.readback.observe_visit(AudioVisitKey::current(bp,f,ctx),ctx.cumulative_frame_nr(),now);
        if let Some(edit)=self.readback.poll() {
            f.actions.push(Action::Toast(audio_feedback_text(audio_edit_feedback(edit,|_,_| AudioFeedback::Unconfirmed))));
        }
        let busy=AUDIO_SETTINGS_PENDING.load(Ordering::Acquire)||settings_managed_audio_busy(bp);
        let cached=Some(bp.sys_status.controls.settings_output_generation());
        let joined=self.readback.fresh(now).and_then(|s|s.graph.as_ref().map(|g|(s,g)))
            .is_some_and(|(s,g)|g.verified.current(SettingsAudioKind::Output).is_some_and(|node|
                bp.sys_status.controls.settings_output_matches(node,g.output_port(&node.target),
                    g.output_epoch,s.ticket.output_generation,now)));
        let observed=self.readback.fresh(now).and_then(|s|
            s.graph.as_ref()?.verified.current(SettingsAudioKind::Input).map(|n|(s.observed_at,n)))
            .filter(|_|!busy);
        let reads=bp.system.request_settings_audio(ctx,!busy,!joined,observed,&bp.sys_status.controls);
        let generation=reads.map(|r|r.output_generation);
        let waiting=reads.is_some_and(|r|r.waiting_before);
        let coherent=settings_audio_generation_matches(self.readback.fresh(now).map(|s|s.ticket),cached,generation);
        let output_join=coherent && joined && reads.is_some_and(|r|r.output_projection_current);
        if !busy && self.readback.needs_coherent_probe(now,waiting,!output_join)
            && let Some(ticket)=self.readback.issue_with_output_generation(now,generation) {
            let (tx,rx)=std::sync::mpsc::channel();
            self.readback.rx=Some(rx);
            let ctx=ctx.clone();
            let invocation=self.invocation.clone().unwrap();
            let visit=self.readback.visit.as_ref().unwrap().live.clone();
            f.app._rt.spawn(async move {
                if !invocation.load(Ordering::Acquire)||!visit.load(Ordering::Acquire){return;}
                let ceiling=audio_mixer::AudioUiPrefs::load_from_disk().max_safe_volume_pct;
                let sample=settings_audio_sample_for(game_input).await;
                if !invocation.load(Ordering::Acquire)||!visit.load(Ordering::Acquire){return;}
                let mut packet=AudioProbeSnapshot::new(ticket,sample,None);
                packet.game_ceiling=Some(ceiling);
                if packet.graph.is_none(){packet.invalidates=true;}
                let _=tx.send(packet);
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            });
        }
        ctx.request_repaint_after(self.readback.repaint_in(now));
        let Some(packet)=self.readback.fresh(now) else {
            return empty(if busy {t!("Applying audio change…")}else if self.readback.rx.is_some(){t!("Checking audio devices…")}else{t!("Audio backend unavailable")});
        };
        let Some(graph)=packet.graph.as_ref() else{return empty(t!("Audio backend unavailable"));};
        let kind=match direction{AudioDirection::Input=>SettingsAudioKind::Input,AudioDirection::Output=>SettingsAudioKind::Output};
        let snap=&graph.verified;
        let Some(current)=snap.current(kind) else{return empty(t!("No verified audio device"));};
        let label=|node:&SettingsAudioNode|super::super::quick_access::qam_friendly_output_label(&node.label,direction.gain_label());
        let current_label=label(current);
        let Some(policy)=snap.policy.as_ref() else{return GameAudioView{current:current_label,..empty(t!("Unavailable"))};};
        let Some(ceiling)=packet.game_ceiling else{return empty(t!("Checking audio devices…"));};
        let managed=match direction {
            AudioDirection::Output=>output_join && settings_master_volume_available(bp.sys_status.can_set_volume,bp.sys_status.volume_percent,Some(current)),
            AudioDirection::Input=>coherent && reads.is_some_and(|r|r.mixer_projection_current)
                && bp.sys_status.can_set_mic && bp.sys_status.controls.mic_source_id.is_some()
                && bp.sys_status.controls.settings_mic_source_matches(current)
                && bp.sys_status.controls.mic_volume_pct.is_some() && bp.sys_status.controls.mic_muted.is_some()
                && current.volume.is_some() && current.mute.is_some(),
        };
        let capture_idle=!game_input || self.input_idle.ticket().is_some() && snap.captures_idle==Some(true);
        let ready=!busy && managed && capture_idle && policy.includes(&current.target);
        let Some(choices)=game_audio_choices(snap,kind,packet.ticket,ceiling,ready,direction.gain_label()) else{
            return GameAudioView{current:current_label,..empty(t!("Unavailable"))};
        };
        let reason=if busy{t!("Applying audio change…")}else if !capture_idle{
            t!("Input selection is unavailable while capture is active or unverified.")
        }else if !ready{t!("Read-only")}else{""};
        let current_label = if game_input {
            choices.iter().find(|row| row.current).map_or(current_label, |row| row.label.clone())
        } else { current_label };
        GameAudioView{choices,current:current_label,reason}
    }
    pub fn submit(&mut self,bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,choice:GameAudioChoice)->bool {
        use std::sync::atomic::Ordering;
        if !choice.enabled||!self.live()||!bp.in_game_normal_play()||f.app.demo||f.app.exiting
            ||settings_managed_audio_busy(bp){return false;}
        let now=Instant::now();
        let Some(packet)=self.readback.fresh(now).filter(|s|s.ticket==choice.ticket) else{return false;};
        let Some(graph)=packet.graph.as_ref() else{return false;};
        let request=choice.request;
        let snap=&graph.verified;
        let input_idle = if request.target.kind == SettingsAudioKind::Input {
            self.input_idle.observe(f.app.state.voice.call.is_some(), f.app.state.voice_call_scope.is_some(),
                recording::RecordingManager::qam_input_route_idle());
            let Some(interval) = self.input_idle.ticket() else { return false; };
            Some(interval)
        } else { None };
        let expected=graph.routes.clone();
        let clear=matches!(request.edit,SettingsAudioEdit::FollowDefault{..});
        if (if clear{request.clear_default_if_fresh(snap).is_none()}else{request.command_if_fresh(snap).is_none()}){return false;}
        let generation=Some(bp.sys_status.controls.settings_output_generation());
        if packet.ticket.output_generation!=generation{return false;}
        let output_guard=if request.target.kind==SettingsAudioKind::Output {
            let Some(current)=snap.current(SettingsAudioKind::Output) else{return false;};
            let Some(epoch)=graph.output_epoch else{return false;};
            let Some(current_port)=graph.output_port(&current.target) else{return false;};
            let Some(requested_port)=graph.output_port(&request.target) else{return false;};
            if !bp.sys_status.can_set_volume||!bp.sys_status.controls.settings_output_matches(current,Some(current_port),Some(epoch),
                packet.ticket.output_generation,now){return false;}
            let Some(lease)=bp.sys_status.controls.settings_output_lease()else{return false;};
            Some(SettingsOutputWriteGuard{epoch,lease,current:current.target.clone(),current_port:current_port.clone(),
                requested:request.target.clone(),requested_port:requested_port.clone()})
        }else{
            let Some(current)=snap.current(SettingsAudioKind::Input)else{return false;};
            if snap.captures_idle!=Some(true)||!bp.sys_status.can_set_mic
                ||!bp.sys_status.controls.settings_mic_source_matches(current)
                ||bp.sys_status.controls.mic_muted.is_none()||bp.sys_status.controls.mic_volume_pct.is_none(){return false;}
            None
        };
        let Some(visit)=self.readback.visit.as_ref().map(|v|v.live.clone())else{return false;};
        let Some(invocation)=self.invocation.clone()else{return false;};
        if AUDIO_SETTINGS_PENDING.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).is_err(){return false;}
        let pending=AudioSettingsPending;
        let Some(ticket)=self.readback.issue_with_output_generation(now,generation)else{return false;};
        // Never retain a pre-write graph as authority for a second request.
        self.readback.snapshot=None;
        let (tx,rx)=std::sync::mpsc::channel();self.readback.rx=Some(rx);
        let ctx=ctx.clone();
        let wake=current_wake_epoch();
        let deadline=now+AUDIO_EXPIRES;
        let drawn_at=choice.ticket.started_at;
        f.app._rt.spawn(async move {
            let sample=settings_audio_execute(&request,&expected,&visit,output_guard.as_ref(),Some((invocation.as_ref(),wake,deadline)),input_idle.as_deref(),drawn_at).await
                .map_err(|_|AudioSampleError::Unavailable);
            let edit=if sample.is_ok(){AudioEditOutcome::Confirmed{preferred_sink:None,dock:None}}else{AudioEditOutcome::Unconfirmed};
            let mut packet=AudioProbeSnapshot::new(ticket,sample,Some(edit));
            if invocation.load(Ordering::Acquire)&&visit.load(Ordering::Acquire){
                packet.game_ceiling=Some(audio_mixer::AudioUiPrefs::load_from_disk().max_safe_volume_pct);
                let _=tx.send(packet);
            }
            drop(pending);ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AudioSampleError { Unavailable, ScopeChanged }

#[derive(Debug, PartialEq, Eq)]
enum AudioEditOutcome {
    Confirmed { preferred_sink: Option<String>, dock: Option<AudioDockOrigin> },
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AudioDockOrigin {
    revision: u64,
    // The native external output generation, or 0 for a verified handheld
    // topology. Retain the actual loaded profile, not a UI selection.
    generation: u64,
    profile: dock_profile::DockStateMachine,
}

impl AudioDockOrigin {
    fn same_target(&self, other: &Self) -> bool {
        let a = self.profile.active_plan();
        let b = other.profile.active_plan();
        self.revision == other.revision && self.generation == other.generation
            && self.profile.active_profile_owner() == other.profile.active_profile_owner()
            && a.mode_state == b.mode_state && a.connector_id == b.connector_id
            && a.audio_sink == b.audio_sink
    }
}

// Do not silently replace an unreadable or malformed store with defaults.
// Same bounded typed format as the dock profile writer; no user/device
// operation is performed by this reader.
fn audio_dock_store() -> Option<dock_profile::DockStateMachine> {
    use std::io::Read as _;
    let path = dock_profile::DockStateMachine::default_store_path()?;
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound =>
            return Some(dock_profile::DockStateMachine::with_defaults()),
        Err(_) => return None,
    };
    const MAX: u64 = 64 * 1024;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX {
        return None;
    }
    let mut raw = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX + 1).read_to_end(&mut raw).ok()?;
    if raw.len() as u64 > MAX { return None; }
    let typed: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    // Do not rewrite a store with a managed display transaction journal,
    // even if the native guardian has already stopped previewing.
    if ["pending_mode_save", "pending_scale_save"].iter().any(|key| typed.get(*key).is_some_and(|pending| !pending.is_null())) { return None; }
    serde_json::from_value(typed).ok()
}

// For the managed native target, a zero guardian generation alone does not
// establish handheld mode. Require the physical DSI connector and explicit
// disconnected DP/HDMI statuses. For a dock, require one connected physical
// head and the same guardian-confirmed connector/generation. No output
// mutation or new discovery command is issued.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn audio_dock_reconcile(profile: &mut dock_profile::DockStateMachine) -> Option<u64> {
    use crate::odin_sway::output_mode::{self, Phase};
    if !dock_profile::live_dock_session() { return None; }
    let mut panel = false;
    let mut external = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir("/sys/class/drm").ok()? {
        let entry = entry.ok()?;
        let filename = entry.file_name();
        let name = filename.to_str()?;
        let connector = dock_profile::parse_drm_connector_name(name);
        let dsi = name.strip_prefix("card").and_then(|s| s.split_once('-'))
            .is_some_and(|(card, suffix)| !card.is_empty() && card.bytes().all(|b| b.is_ascii_digit())
                && suffix == "DSI-1");
        if connector.is_none() && !dsi { continue; }
        let raw = std::fs::read_to_string(entry.path().join("status")).ok()?;
        let connected = match raw.trim() {
            "connected" => true, "disconnected" => false, _ => return None,
        };
        if dsi && connected { panel = true; }
        if let Some(connector) = connector && connected { external.insert(connector); }
    }
    let guard = output_mode::snapshot();
    if external.is_empty() && panel && guard.generation == 0 {
        profile.select_owned_handheld();
        return Some(0);
    }
    if external.len() != 1 || guard.generation == 0 || !external.contains(&guard.connector)
        || !matches!(guard.phase, Phase::Idle | Phase::Confirmed | Phase::Reverted)
        || guard.remaining_ms != 0 { return None; }
    let mode = guard.current?;
    let rounded = dock_profile::DisplayMode::new(mode.width, mode.height, mode.mhz.checked_add(500)? / 1000);
    let probe = dock_profile::ExternalDisplayProbe {
        connector_id: guard.connector.clone(), connected: true, mode: Some(rounded), hdr_active: false,
    };
    let owner = output_mode::profile_owner(&guard)?;
    profile.select_owned_profile(&probe, &owner, rounded).then_some(guard.generation)
}

fn capture_audio_dock(revision: u64) -> Option<AudioDockOrigin> {
    let mut profile = audio_dock_store()?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let generation = audio_dock_reconcile(&mut profile)?;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let generation = { let _ = &mut profile; 0 };
    Some(AudioDockOrigin { revision, generation, profile })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioFeedback { Applied, LiveOnlySaveFailed, LiveOnlyDockChanged, Unconfirmed }

fn audio_edit_feedback(edit: AudioEditOutcome, persist: impl FnOnce(String, Option<AudioDockOrigin>) -> AudioFeedback) -> AudioFeedback {
    match edit {
        AudioEditOutcome::Confirmed { preferred_sink: Some(sink), dock } => persist(sink, dock),
        AudioEditOutcome::Confirmed { preferred_sink: None, .. } => AudioFeedback::Applied,
        AudioEditOutcome::Unconfirmed => AudioFeedback::Unconfirmed,
    }
}

fn audio_feedback_text(feedback: AudioFeedback) -> String {
    match feedback {
        AudioFeedback::Applied => t!("Audio settings updated").into(),
        AudioFeedback::LiveOnlySaveFailed => steam_system_text(
            "Audio output changed for this session, but the dock preference could not be saved.",
            "La sortie audio a changé pour cette session, mais la préférence du profil d’accueil n’a pas été enregistrée.",
            "La salida de audio cambió para esta sesión, pero no se pudo guardar la preferencia de la base.",
            "Аудиовыход изменён для этого сеанса, но настройку док-станции не удалось сохранить.",
            "音频输出已在本次会话生效，但底座偏好未能保存。").into(),
        AudioFeedback::LiveOnlyDockChanged => steam_system_text(
            "Audio output changed for this session; dock profile changed or is unavailable. Preference not saved.",
            "La sortie audio a changé pour cette session ; le profil d’accueil a changé ou est indisponible. Préférence non enregistrée.",
            "La salida de audio cambió para esta sesión; el perfil de la base cambió o no está disponible. Preferencia no guardada.",
            "Аудиовыход изменён для этого сеанса; профиль док-станции изменился или недоступен. Настройка не сохранена.",
            "音频输出已在本次会话生效；底座配置已变更或不可用，偏好未保存。").into(),
        AudioFeedback::Unconfirmed => format!("{}: {}", t!("Action failed"),
            t!("Audio changed or did not confirm the action. Check the current device and retry.")),
    }
}

// Persist the choice only on the original, still verified profile, using a
// fresh current store rather than an old Settings cache. Do not paint a
// durable preference if the disk readback failed. The already confirmed
// *live* device remains the readback receipt and is never rolled back here.
fn audio_dock_save_candidate(origin: &AudioDockOrigin, current: &AudioDockOrigin,
    sink: &str) -> Option<dock_profile::DockStateMachine> {
    if sink.trim().is_empty() || !origin.same_target(current) { return None; }
    let mut next = current.profile.clone();
    next.set_preferred_audio_sink(sink);
    Some(next)
}

fn persist_confirmed_audio_sink(bp: &mut BigPicture, sink: String, origin: Option<AudioDockOrigin>) -> AudioFeedback {
    let Some(origin) = origin else { return AudioFeedback::LiveOnlyDockChanged; };
    let Some(current) = capture_audio_dock(bp.settings.dock_revision) else { return AudioFeedback::LiveOnlyDockChanged; };
    let Some(next) = audio_dock_save_candidate(&origin, &current, &sink) else { return AudioFeedback::LiveOnlyDockChanged; };
    // Recheck the exact current profile and actual native identity just before
    // the existing atomic writer. A newer display preference must not be
    // replaced by a stale audio completion.
    if capture_audio_dock(bp.settings.dock_revision).as_ref() != Some(&current) {
        return AudioFeedback::LiveOnlyDockChanged;
    }
    let saved = audio_save_feedback(next.save_to_disk());
    if saved == AudioFeedback::Applied {
        bp.settings.dock_machine = Some(next);
        bp.settings.dock_revision = bp.settings.dock_revision.wrapping_add(1);
    }
    saved
}

// Exercise the same audio candidate transaction without touching a device.
#[cfg(test)]
#[test]
fn m48b_audio_candidate_is_bound_to_the_verified_owner_not_the_port_label() {
    let probe = dock_profile::ExternalDisplayProbe {
        connector_id: "DP-1".into(), connected: true,
        mode: Some(dock_profile::DisplayMode::EXTERNAL_1080P_60), hdr_active: false,
    };
    let mut a = dock_profile::DockStateMachine::with_defaults();
    let mut b = a.clone();
    assert!(a.select_owned_profile(&probe, &"a".repeat(64), probe.mode.unwrap()));
    assert!(b.select_owned_profile(&probe, &"b".repeat(64), probe.mode.unwrap()));
    let origin = AudioDockOrigin { revision: 2, generation: 9, profile: a };
    let replacement = AudioDockOrigin { revision: 2, generation: 9, profile: b };
    assert!(audio_dock_save_candidate(&origin,&replacement,"synthetic-sink").is_none());
    let same = audio_dock_save_candidate(&origin,&origin,"synthetic-sink").unwrap();
    assert_eq!(same.active_plan().audio_sink,"synthetic-sink");
    assert_eq!(same.active_profile_owner(),origin.profile.active_profile_owner());
}

fn audio_save_feedback(saved: std::io::Result<()>) -> AudioFeedback {
    match saved {
        Ok(()) => AudioFeedback::Applied,
        Err(err) => {
            tracing::warn!(area = "audio-route", kind = ?err.kind(), "failed to persist confirmed audio route");
            AudioFeedback::LiveOnlySaveFailed
        }
    }
}

impl AudioProbeSnapshot {
    fn new(ticket: AudioTicket, sample: Result<SampledAudio, AudioSampleError>, edit: Option<AudioEditOutcome>) -> Self {
        let invalidates = matches!(&sample, Err(AudioSampleError::ScopeChanged));
        let (observed_at, graph) = match sample {
            Ok(SampledAudio { observed_at, graph }) => (observed_at, Some(graph)),
            Err(_) => (Instant::now(), None),
        };
        Self { ticket, observed_at, graph, edit, invalidates, game_ceiling: None }
    }
}

const AUDIO_REFRESH: Duration = Duration::from_secs(2);
const AUDIO_EXPIRES: Duration = Duration::from_secs(6);

struct AudioVisit {
    id: u64,
    key: AudioVisitKey,
    frame: u64,
    shown_at: Instant,
    live: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for AudioVisit {
    fn drop(&mut self) { self.live.store(false, std::sync::atomic::Ordering::Release); }
}

#[derive(Default)]
pub(super) struct SettingsAudioReadback {
    generation: u64,
    visit: Option<AudioVisit>,
    expected: Option<AudioTicket>,
    rx: Option<std::sync::mpsc::Receiver<AudioProbeSnapshot>>,
    snapshot: Option<AudioProbeSnapshot>,
    attempted_at: Option<Instant>,
    output_recheck_at: Option<Instant>,
}

impl SettingsAudioReadback {
    pub(super) fn retire(&mut self) {
        self.visit = None;
        self.expected = None;
        self.rx = None;
        self.snapshot = None;
        self.attempted_at = None;
        self.output_recheck_at = None;
    }

    fn advance(&mut self) -> Option<u64> {
        self.generation = self.generation.checked_add(1)?;
        Some(self.generation)
    }

    fn observe_visit(&mut self, key: AudioVisitKey, frame: u64, now: Instant) {
        if let Some(visit) = self.visit.as_mut()
            && visit.key == key
            && (frame == visit.frame || visit.frame.checked_add(1) == Some(frame))
            && now.checked_duration_since(visit.shown_at).is_some_and(|gap| gap < AUDIO_EXPIRES)
        {
            visit.frame = frame;
            visit.shown_at = now;
            return;
        }
        self.retire();
        if let Some(id) = self.advance() {
            self.visit = Some(AudioVisit { id, key, frame, shown_at: now,
                live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)) });
        }
    }

    fn issue(&mut self, now: Instant) -> Option<AudioTicket> {
        self.issue_with_output_generation(now,None)
    }

    fn issue_with_output_generation(&mut self, now:Instant, output_generation:Option<u64>)->Option<AudioTicket> {
        let visit = self.visit.as_ref()?.id;
        let ticket = AudioTicket { visit, request: self.advance()?, started_at: now,output_generation };
        self.expected = Some(ticket);
        self.rx = None;
        Some(ticket)
    }

    fn accept(&mut self, now: Instant, mut packet: AudioProbeSnapshot) -> Option<AudioEditOutcome> {
        // Completion order cannot supersede request order, even when an older
        // worker completed or delivered its failure after a newer success.
        if self.expected != Some(packet.ticket)
            || self.visit.as_ref().map(|visit| visit.id) != Some(packet.ticket.visit)
        {
            return None;
        }
        self.expected = None;
        if packet.observed_at < packet.ticket.started_at
            || now.checked_duration_since(packet.observed_at).is_none_or(|age| age >= AUDIO_EXPIRES)
            || self.snapshot.as_ref().is_some_and(|old| old.observed_at > packet.observed_at)
        {
            self.attempted_at = None;
            return None;
        }
        self.attempted_at = Some(packet.observed_at);
        let edit = packet.edit.take();
        if packet.graph.is_some() {
            self.snapshot = Some(packet);
        } else if packet.invalidates || edit == Some(AudioEditOutcome::Unconfirmed) {
            // A current edit might have reached the daemon even if readback
            // failed. Reprobe instead of authorizing another write on old data.
            self.snapshot = None;
            self.attempted_at = None;
        }
        edit
    }

    fn poll(&mut self) -> Option<AudioEditOutcome> {
        use std::sync::mpsc::TryRecvError;
        match self.rx.as_ref()?.try_recv() {
            Ok(packet) => {
                self.rx = None;
                #[cfg(target_os = "linux")]
                if self.expected == Some(packet.ticket) {
                    if let Some(graph) = packet.graph.as_ref() {
                        let server = graph.routes.server;
                        if settings_audio_peer().is_none_or(|(_, dev, ino)| (dev, ino) != (server.socket_device, server.socket_inode))
                            || graph.verified.policy.as_ref().is_some_and(|p| settings_wire_peer(server).map(|(_,s)| s) != Some(p.socket)) {
                            self.expected = None;
                            self.attempted_at = None;
                            self.snapshot = None;
                            return None;
                        }
                    }
                }
                self.accept(Instant::now(), packet)
            }
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                self.expected = None;
                None
            }
            Err(TryRecvError::Empty) => None,
        }
    }

    fn fresh(&self, now: Instant) -> Option<&AudioProbeSnapshot> {
        self.snapshot.as_ref().filter(|p| now.checked_duration_since(p.observed_at)
            .is_some_and(|age| age < AUDIO_EXPIRES))
    }

    /// Mismatched independently sampled routes trigger a fresh read, at
    /// most once per two seconds. Never re-authorize the old graph ticket or
    /// cancel an already-issued edit in order to schedule a probe.
    fn recheck_output(&mut self, now:Instant) {
        if self.visit.is_some() && self.rx.is_none()
            && self.output_recheck_at.is_none_or(|at|now.checked_duration_since(at)
                .is_some_and(|age|age>=AUDIO_REFRESH))
        {
            self.output_recheck_at=Some(now);
            self.attempted_at=None;
        }
    }

    fn needs_probe(&mut self, now: Instant) -> bool {
        // On expiry the entire graph (including Bluetooth cards) and its
        // authorization disappear together, even if a refresh is in flight.
        if self.snapshot.is_some() && self.fresh(now).is_none() {
            self.snapshot = None;
            self.attempted_at = None;
        }
        self.visit.is_some() && self.rx.is_none() && self.attempted_at
            .and_then(|at| now.checked_duration_since(at)).is_none_or(|age| age >= AUDIO_REFRESH)
    }

    // The first graph read can run alongside the managed pair. Once a
    // graph has been requested, wait for an actual queued/active managed
    // read to finish rather than repeatedly probing the older generation.
    fn needs_coherent_probe(&mut self, now: Instant, waiting_before: bool, output_mismatch: bool) -> bool {
        let first = self.visit.as_ref().is_some_and(|v| self.generation == v.id);
        if !waiting_before && output_mismatch && self.fresh(now).is_some() {
            self.recheck_output(now);
        }
        let due = self.needs_probe(now);
        due && (!waiting_before || first)
    }

    fn repaint_in(&self, now: Instant) -> Duration {
        let remaining = |at: Instant, ttl: Duration| {
            ttl.saturating_sub(now.checked_duration_since(at).unwrap_or_default())
        };
        let expiry = self.fresh(now).map(|p| remaining(p.observed_at, AUDIO_EXPIRES));
        let refresh = self.attempted_at.filter(|_| self.rx.is_none())
            .map(|at| remaining(at, AUDIO_REFRESH)).filter(|d| !d.is_zero());
        expiry.into_iter().chain(refresh).min().unwrap_or(Duration::from_secs(1))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct BluetoothProbeSnapshot {
    pub(super) adapter: bluez_manager::BluetoothAdapterState,
    pub(super) rfkill: Vec<bluez_manager::RfkillEntry>,
    pub(super) devices: Vec<bluez_manager::BluetoothDeviceInfo>,
    pub(super) available: bool,
    pub(super) failure: Option<bluez_manager::BtNativeFailure>,
    // Presentation-only labels tied to exact current tickets, never write authority.
    pub(super) presented_identities: Vec<BtIdentityPresentation>,
    // Timestamp from the worker before sampling, never the UI receipt time.
    pub(super) sampled_at: Option<Instant>,
    pub(super) witnesses: Vec<bluez_manager::BtDeviceWitness>,
    pub(super) scan_controller: Option<bluez_manager::ScanController>,
    // Local presentation only, never evidence from BlueZ and never used by
    // the writer or a device ticket. Rebuilt from the current ROOT visit.
    pub(super) device_readout: Option<BtDeviceReadout>,
}

impl BluetoothProbeSnapshot {
    fn scan_origin(&self) -> Option<bluez_manager::ScanOrigin> {
        if !self.available || !self.adapter.powered || bt_radio_blocked(self) { return None; }
        bluez_manager::ScanOrigin::from_inventory(self.scan_controller.as_ref(), &self.rfkill)
    }
}

fn current_scan_click(
    at: Option<Instant>, shown: Option<bluez_manager::ScanOrigin>,
    live: Option<&(Instant, BluetoothProbeSnapshot)>,
) -> Option<bluez_manager::ScanOrigin> {
    let shown = shown?;
    let (published, snap) = live?;
    (Some(*published) == at && snap.scan_origin().as_ref() == Some(&shown)).then_some(shown)
}

#[derive(Clone, Debug, Default)]
pub(super) struct HardwareProbeSnapshot {
    pub(super) system: hardware_info::OdinSystemSummary,
    battery: Option<BatteryHealthSample>,
    wake: u64,
    pub(super) npu: hardware_info::ReadOnlyNpuSummary,
    pub(super) charge_limit: armada_power::ChargeLimitSupport,
}

#[derive(Clone, Copy, Debug)]
struct BatteryHealthSample {
    sampled_at: Instant,
    wake: u64,
    value: hardware_info::BatteryHealthTelemetry,
}

impl HardwareProbeSnapshot {
    // System identity facts only belong to the wake that acquired them.
    fn system_snapshot_at(&self, wake: u64) -> Option<&Self> {
        (self.wake == wake).then_some(self)
    }

    pub(super) fn battery_health_at(
        &self,
        wake: u64,
        now: Instant,
    ) -> Option<(Instant, hardware_info::BatteryHealthTelemetry)> {
        let sample = self.battery?;
        (sample.wake == wake
            && super::power::battery_health_readback_current(sample.sampled_at, now))
        .then_some((sample.sampled_at, sample.value))
    }
}

#[derive(Clone, Debug)]
pub(super) struct ClockDiagSnapshot {
    pub(super) timedatectl: Option<net_diag::TimedatectlInfo>,
    pub(super) chrony: Option<net_diag::ChronyTrackingInfo>,
    pub(super) http_utc: Option<u64>,
    pub(super) status: clock_recovery::ClockRecoveryStatus,
    pub(super) checked_unix: u64,
}

pub(super) struct ClockProbeReceipt {
    diagnostic: ClockDiagSnapshot,
    readback: Option<(bool, String)>,
    sampled_at: Instant,
}

/// Fence shared and private clock diagnostics by witness generation and actual
/// sampling time without synthesizing a suspend or treating a clock step as sync.
#[derive(Default)]
pub(super) struct SettingsClockReadback {
    epoch: Option<u64>,
    wall_sample: Option<(Instant, u64)>,
    generation: u64,
    running: Option<u64>,
    needs_probe: bool,
    explicit: bool,
    explicit_receipt_at: Option<Instant>,
    sync_warning: Option<clock_recovery::ClockRecoveryStatus>,
    local: Option<(Instant, (bool, String))>,
    shared: Option<clock_recovery::ClockReadbackWitness>,
    before_step: Option<(u64, Instant)>,
    step_at: Option<Instant>,
    last_probe_at: Option<Instant>,
}

impl SettingsClockReadback {
    fn wall_step(&self, now: Instant, wall: Option<u64>) -> bool {
        let (Some((at, previous)), Some(wall)) = (self.wall_sample, wall) else { return false };
        let Some(elapsed) = now.checked_duration_since(at) else { return true };
        previous.saturating_add(elapsed.as_secs()).abs_diff(wall) > clock_recovery::DEFAULT_CLOCK_JUMP_THRESHOLD_SECS
    }

    fn fresh_at(&self, epoch: u64, now: Instant, wall: Option<u64>) -> bool {
        self.epoch.is_none_or(|previous| previous == epoch) && !self.wall_step(now, wall)
    }

    fn accepts_shared(&self, now: Instant, witness: &clock_recovery::ClockReadbackWitness) -> bool {
        if !witness.fresh_at(now) {
            return false;
        }
        if let Some((old_gen, old_at)) = self.before_step
            && (witness.sampled_at < old_at || (witness.generation == old_gen && witness.sampled_at <= old_at))
        {
            return false;
        }
        if self.step_at.is_some_and(|step_at| witness.sampled_at < step_at) {
            return false;
        }
        if let Some(current) = &self.shared
            && (witness.sampled_at < current.sampled_at
                || (witness.sampled_at == current.sampled_at && witness.generation < current.generation))
        {
            return false;
        }
        true
    }

    fn shared_fresh_at(&self, now: Instant) -> Option<&(bool, String)> {
        self.shared.as_ref().filter(|w| w.fresh_at(now)).map(|w| &w.value)
    }

    fn local_fresh_at(&self, now: Instant) -> Option<&(bool, String)> {
        self.local.as_ref()
            .filter(|(at, _)| now.checked_duration_since(*at)
                .is_some_and(|age| age < clock_recovery::CLOCK_READBACK_MAX_AGE))
            .map(|(_, value)| value)
    }

    fn explicit_pending(&self) -> bool {
        self.explicit && self.running == Some(self.generation)
    }

    fn explicit_receipt_fresh(&self, now: Instant) -> bool {
        self.explicit_receipt_at.and_then(|at| now.checked_duration_since(at))
            .is_some_and(|age| age < clock_recovery::CLOCK_READBACK_MAX_AGE)
    }

    fn observe(
        &mut self,
        epoch: u64,
        now: Instant,
        wall: Option<u64>,
        shared: Option<clock_recovery::ClockReadbackWitness>,
    ) -> bool {
        let new_epoch = self.epoch != Some(epoch);
        let step = !new_epoch && self.wall_step(now, wall);
        let old_shared = self.shared.clone();
        if new_epoch {
            self.before_step = None;
            self.step_at = None;
            self.last_probe_at = None;
            self.shared = None;
        } else if step {
            self.step_at = Some(now);
            if let Some(prev) = self.shared.as_ref() {
                self.before_step = Some(prev.stamp());
            }
            self.last_probe_at = None;
            self.shared = None;
        }
        self.epoch = Some(epoch);
        if let Some(wall) = wall { self.wall_sample = Some((now, wall)); }
        self.shared = match shared {
            None => None,
            Some(witness) if self.accepts_shared(now, &witness) => Some(witness),
            Some(_) => self.shared.take().filter(|w| w.fresh_at(now)),
        };
        let local_expired = self.local.as_ref().is_some_and(|(at, _)| {
            !now.checked_duration_since(*at)
                .is_some_and(|age| age < clock_recovery::CLOCK_READBACK_MAX_AGE)
        });
        if local_expired {
            self.local = None;
        }
        // Background witnesses may supersede background work, but never a
        // same-wake manual probe or its still-fresh result (including no readback).
        let explicit_authority = self.explicit_pending() || self.explicit_receipt_fresh(now);
        let changed_readback = !explicit_authority && old_shared != self.shared
            && (old_shared.is_some() || self.local.is_some() || self.running.is_some());
        if new_epoch || step || changed_readback {
            self.generation = self.generation.wrapping_add(1);
            self.local = None;
            self.explicit_receipt_at = None;
            self.needs_probe = (new_epoch || step || (self.shared.is_none() && old_shared.is_some()))
                && self.shared.is_none();
            return true;
        }
        let explicit_expired = self.explicit_receipt_at.is_some() && !self.explicit_receipt_fresh(now);
        if explicit_expired { self.explicit_receipt_at = None; }
        if (local_expired || explicit_expired) && self.shared.is_none() && !self.explicit_pending() {
            self.needs_probe = true;
            return true;
        }
        if self.shared.is_some() { self.needs_probe = false; }
        false
    }

    fn reserve(&mut self, explicit: bool, now: Instant) -> bool {
        if self.running.is_some() { return false; }
        if !explicit {
            if !self.needs_probe { return false; }
            if self.last_probe_at.is_some_and(|at| {
                now.saturating_duration_since(at) < clock_recovery::CLOCK_READBACK_REFRESH_AFTER
            }) {
                return false;
            }
        }
        self.running = Some(self.generation);
        self.explicit = explicit;
        self.needs_probe = false;
        true
    }

    fn finish(&mut self, now: Instant) -> bool {
        let matched = self.running.take() == Some(self.generation);
        if matched {
            self.last_probe_at = Some(now);
        }
        matched
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WifiCardPhase {
    Connecting,
    Unconfirmed,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiCardPhase {
    fn failure_label(self) -> Option<&'static str> {
        (self == Self::Unconfirmed).then(|| t!("Wi-Fi connection not confirmed."))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) struct WifiCardAttempt {
    target: WifiOrigin,
    scope: RadioSettingsVisit,
    ticket: u64,
    scan_epoch: u64,
    before_receipt: u64,
    started: Instant,
    started_frame: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiCardAttempt {
    fn retired(&self, scope: RadioSettingsVisit, scan_epoch: u64, receipt: u64,
        busy: bool, scanning: bool, exact_result: bool, frame: u64, now: Instant) -> bool
    {
        scope != self.scope || scan_epoch != self.scan_epoch || scanning
            || now.checked_duration_since(self.started).is_none_or(|age| age >= Duration::from_secs(25))
            || (receipt != self.before_receipt && receipt != self.before_receipt.wrapping_add(1))
            // A settled snapshot without this exact accepted job's result
            // retires the card. A later unrelated busy/receipt cannot revive
            // it. Allow the admission frame's old pre-submit cache only.
            || (frame != self.started_frame && !busy && !exact_result)
    }

    fn phase(
        &self,
        net: &net_diag::WifiNetwork,
        scan: &[net_diag::WifiNetwork],
        scan_epoch: u64,
        receipt: u64,
        busy: bool,
        exact_result: bool,
        now: Instant,
    ) -> Option<WifiCardPhase> {
        let WifiOrigin::AccessPoint { bssid, ssid, security } = &self.target else { return None; };
        if now.checked_duration_since(self.started)? >= Duration::from_secs(25)
            || net.in_use || !net.bssid.eq_ignore_ascii_case(bssid) || net.ssid != *ssid
            || net.security != *security
            || unique_wifi_index(scan, |row| row.bssid.eq_ignore_ascii_case(bssid)).is_none()
        {
            return None;
        }
        if scan_epoch != self.scan_epoch {
            return None;
        }
        if busy && receipt == self.before_receipt {
            Some(WifiCardPhase::Connecting)
        } else if !busy && exact_result && receipt == self.before_receipt.wrapping_add(1) {
            // The immutable W09 AP action owns this receipt. It could not prove
            // association to this card. Do not turn this into a success by SSID.
            Some(WifiCardPhase::Unconfirmed)
        } else {
            None
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn steam_wifi_card_title(ssid: &str, phase: Option<WifiCardPhase>) -> String {
    // The title is presentation only. Preserve the unmodified SSID in the
    // actual action; do not render line separators or bidi override controls.
    // The existing native peer painter gives this run its own width and clip.
    let name = ssid.chars().map(|ch| match ch {
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
        ch if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') => ' ',
        ch => ch,
    }).collect::<String>();
    let name = if name.trim().is_empty() { t!("Unknown") } else { &name };
    match phase {
        None | Some(WifiCardPhase::Unconfirmed) => name.to_owned(),
        Some(WifiCardPhase::Connecting) => format!("{name} · {}", t!("Connecting…")),
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn remember_wifi_card(bp: &mut BigPicture, origin: &WifiOrigin, scope: RadioSettingsVisit,
    ticket: u64, scan_epoch: u64, before_receipt: u64, ctx: &egui::Context) {
    if bp.is_steam_skin() && !bp.in_game() && matches!(origin, WifiOrigin::AccessPoint { .. }) {
        bp.settings.wifi_card_attempt = Some(WifiCardAttempt {
            target: origin.clone(), scope, ticket, scan_epoch, before_receipt, started: Instant::now(),
            started_frame: ctx.cumulative_frame_nr(),
        });
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum WifiOrigin {
    Hidden,
    Scan,
    AccessPoint { bssid: String, ssid: String, security: net_diag::WifiSecurity },
    Forget { uuid: String, name: String, active: bool },
    Reconnect(String),
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_ap_rows(scan: &[net_diag::WifiNetwork], steam_launcher: bool) -> Vec<(usize, &net_diag::WifiNetwork)> {
    // Preserve the original snapshot indices consumed by the native peer
    // painter. Only presentation order changes; every entry remains scrollable.
    let mut rows: Vec<_> = scan.iter().enumerate().collect();
    if steam_launcher { rows.sort_by_key(|(_, ap)| !ap.in_use); }
    rows
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_saved_rows(profiles: &[net_diag::SavedWifiNetwork]) -> impl Iterator<Item = (usize, &net_diag::SavedWifiNetwork)> {
    profiles.iter().enumerate()
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_row(key: &str) -> Id {
    Id::unique(("bp-set-row", INTERNET, key))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_ap_key(index: usize, bssid: &str) -> String {
    // Steam's scan-row painter consumes the current index and BSSID, not a persistent identity.
    format!("net-wifi-ap-{index}-{bssid}")
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_saved_forget_key(index: usize, uuid: &str) -> String {
    format!("net-wifi-saved-forget-{index}-{uuid}")
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_saved_connect_key(index: usize, uuid: &str) -> String {
    format!("net-wifi-saved-conn-{index}-{uuid}")
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn unique_wifi_index<T>(rows: &[T], matches: impl Fn(&T) -> bool) -> Option<usize> {
    let mut hits = rows.iter().enumerate().filter(|(_, row)| matches(row));
    let first = hits.next()?.0;
    hits.next().is_none().then_some(first)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiOrigin {
    fn ap(net: &net_diag::WifiNetwork, scan: &[net_diag::WifiNetwork]) -> Self {
        let origin = Self::AccessPoint { bssid: net.bssid.clone(), ssid: net.ssid.clone(), security: net.security };
        if origin.ap_index(scan).is_some() { origin } else { Self::Scan }
    }

    fn ap_index(&self, scan: &[net_diag::WifiNetwork]) -> Option<usize> {
        let Self::AccessPoint { bssid, ssid, security } = self else { return None; };
        // Match the backend's unicast BSSID rule and uniqueness over the
        // entire snapshot, not just the first matching SSID or visible rows.
        if !bluez_manager::is_valid_mac(bssid) || bssid == "00:00:00:00:00:00"
            || !u8::from_str_radix(&bssid[..2], 16).is_ok_and(|byte| byte & 1 == 0)
        { return None; }
        let index = unique_wifi_index(scan, |n| n.bssid.eq_ignore_ascii_case(bssid))?;
        let row = &scan[index];
        (row.ssid == *ssid && row.security == *security).then_some(index)
    }

    fn confirmed_active(&self, scan: &[net_diag::WifiNetwork]) -> bool {
        self.ap_index(scan).is_some_and(|exact| unique_wifi_index(scan, |n| n.in_use) == Some(exact))
    }

    fn forget(uuid: &str, profiles: &[net_diag::SavedWifiNetwork]) -> Self {
        if !net_diag::is_valid_nmcli_uuid(uuid) { return Self::Scan; }
        let Some(index) = unique_wifi_index(profiles, |p| p.uuid.eq_ignore_ascii_case(uuid))
            else { return Self::Scan; };
        let p = &profiles[index];
        Self::Forget { uuid: p.uuid.to_ascii_lowercase(), name: p.name.clone(), active: p.active }
    }

    fn reconnect(uuid: &str, profiles: &[net_diag::SavedWifiNetwork]) -> Self {
        let origin = Self::Reconnect(uuid.to_owned());
        if origin.profile_index(profiles).is_some() { origin } else { Self::Scan }
    }

    fn profile_index(&self, profiles: &[net_diag::SavedWifiNetwork]) -> Option<usize> {
        let uuid = match self {
            Self::Forget { uuid, .. } | Self::Reconnect(uuid) => uuid,
            _ => return None,
        };
        if !net_diag::is_valid_nmcli_uuid(uuid) { return None; }
        let index = unique_wifi_index(profiles, |p| p.uuid.eq_ignore_ascii_case(uuid))?;
        let live = &profiles[index];
        match self {
            Self::Forget { name, active, .. } =>
                (live.name == *name && live.active == *active).then_some(index),
            Self::Reconnect(_) => (!live.active).then_some(index),
            _ => None,
        }
    }

    fn resolve(&self, scan: &[net_diag::WifiNetwork], profiles: &[net_diag::SavedWifiNetwork]) -> Id {
        match self {
            Self::Hidden => wifi_row("net-wifi-hidden"),
            Self::AccessPoint { .. } => self.ap_index(scan)
                .map(|i| wifi_row(&wifi_ap_key(i, &scan[i].bssid)))
                .unwrap_or_else(|| wifi_row("net-wifi-scan")),
            Self::Forget { .. } => self.profile_index(profiles)
                .map(|i| wifi_row(&wifi_saved_forget_key(i, &profiles[i].uuid)))
                .unwrap_or_else(|| wifi_row("net-wifi-scan")),
            Self::Reconnect(_) => self.profile_index(profiles)
                .map(|i| wifi_row(&wifi_saved_connect_key(i, &profiles[i].uuid)))
                .unwrap_or_else(|| wifi_row("net-wifi-scan")),
            Self::Scan => wifi_row("net-wifi-scan"),
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
type WifiInventory = Vec<(Id, WifiOrigin)>;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_inventory(scan: &[net_diag::WifiNetwork], profiles: &[net_diag::SavedWifiNetwork]) -> WifiInventory {
    let mut rows: WifiInventory = scan.iter().enumerate()
        .map(|(i, n)| (wifi_row(&wifi_ap_key(i, &n.bssid)), WifiOrigin::ap(n, scan))).collect();
    for (i, p) in wifi_saved_rows(profiles) {
        if !p.active {
            rows.push((wifi_row(&wifi_saved_connect_key(i, &p.uuid)), WifiOrigin::reconnect(&p.uuid, profiles)));
        }
        rows.push((wifi_row(&wifi_saved_forget_key(i, &p.uuid)), WifiOrigin::forget(&p.uuid, profiles)));
    }
    rows
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_refreshed_focus(
    current: Id, previous: &WifiInventory, scan: &[net_diag::WifiNetwork], profiles: &[net_diag::SavedWifiNetwork],
) -> Option<Id> {
    // The previous logical row owns its identity, even if its hashed Id now
    // belongs to a different network at the same index. Ambiguity goes to scan.
    let i = unique_wifi_index(previous, |row| row.0 == current)?;
    Some(previous[i].1.resolve(scan, profiles))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_pressed_matches(pressed: Option<&WifiInventory>, id: Id, origin: &WifiOrigin) -> bool {
    pressed.is_some_and(|rows| unique_wifi_index(rows, |r| r.0 == id)
        .is_some_and(|i| &rows[i].1 == origin && !matches!(origin, WifiOrigin::Scan)))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
struct WifiVisitInventory {
    scope: RadioSettingsVisit,
    rows: WifiInventory,
    prior_rows: WifiInventory,
    prior_frame: Option<u64>,
    pressed: Option<WifiInventory>,
    pressed_frame: Option<u64>,
    action_frame: u64,
    actions: WifiVisitActions,
    prior_actions: WifiVisitActions,
    pressed_actions: WifiVisitActions,
    connected_press_current: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct WifiVisitActions {
    retry: Option<u64>,
    disconnect: Option<u64>,
    forget_epoch: Option<u64>,
    forget_active_ticket: Option<u64>,
    connected_card: Option<ConnectedWifiCard>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ConnectedWifiCard {
    row: Id,
    scan_epoch: u64,
    association: Option<u64>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConnectedWifiGesture { Other, Stale, Open(u64) }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn connected_wifi_gesture(
    inventory: &WifiVisitInventory, scope: RadioSettingsVisit, pointer: bool,
    row: Id, origin: &WifiOrigin, rendered_connected: bool,
) -> ConnectedWifiGesture {
    let (presented, previous) = if pointer {
        (inventory.pressed_actions.connected_card, inventory.pressed.as_ref())
    } else {
        (inventory.prior_actions.connected_card, Some(&inventory.prior_rows))
    };
    let presented = presented.filter(|card| card.row == row);
    if !rendered_connected && presented.is_none() { return ConnectedWifiGesture::Other; }
    // A row that used to be connected never falls through to reconnect or
    // password handling. The A edge needs the previous frame; the pointer
    // edge additionally needs the same card on every held frame.
    let contiguous = if pointer { inventory.connected_press_current } else {
        inventory.prior_frame.and_then(|n| n.checked_add(1)) == Some(inventory.action_frame)
    };
    if inventory.scope != scope || !rendered_connected || !contiguous
        || !wifi_pressed_matches(previous, row, origin)
        || !wifi_pressed_matches(Some(&inventory.rows), row, origin)
        || presented != inventory.actions.connected_card
    {
        return ConnectedWifiGesture::Stale;
    }
    presented.and_then(|card| card.association).map_or(ConnectedWifiGesture::Stale, ConnectedWifiGesture::Open)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
pub(super) struct WifiDetailsOrigin {
    scope: RadioSettingsVisit,
    ap: WifiOrigin,
    association: u64,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn connected_wifi_card(status: &crate::bigpicture::system::SystemStatus) -> Option<ConnectedWifiCard> {
    let live = &status.controls;
    let index = unique_wifi_index(&live.wifi_networks, |ap| ap.in_use)?;
    let net = &live.wifi_networks[index];
    let origin = WifiOrigin::ap(net, &live.wifi_networks);
    let association = (origin.confirmed_active(&live.wifi_networks)
        && status.visible_wifi_link() == default_network_details::Wifi::Connected
        && live.radios.wifi == crate::bigpicture::system::RadioState::On)
        .then(|| live.connected_details_association(&net.bssid)).flatten();
    Some(ConnectedWifiCard { row: wifi_row(&wifi_ap_key(index, &net.bssid)),
        scan_epoch: live.wifi_scan_epoch, association })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn wifi_retry_visit_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-wifi-saved-retry", ctx.viewport_id()))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_inventory_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-wifi-visit-inventory", ctx.viewport_id()))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn reconcile_wifi_inventory(bp: &mut BigPicture, ctx: &egui::Context, scope: RadioSettingsVisit) {
    let key = wifi_inventory_key(ctx);
    let prior = ctx.data(|d| d.get_temp::<WifiVisitInventory>(key));
    let scope_changed = prior.as_ref().is_some_and(|v| v.scope != scope);
    if scope_changed {
        // A lease from another account, login or visit cannot authorize the
        // newly presented root, even when an AP's geometry and BSSID match.
        bp.focus.take_press();
    }
    let old = prior.filter(|v| v.scope == scope);
    let live = &bp.sys_status.controls;
    let rows = wifi_inventory(&live.wifi_networks, &live.saved_wifi);
    let retry_key = wifi_retry_visit_key(ctx);
    let retry = ctx.data(|d| d.get_temp::<(RadioSettingsVisit, u64)>(retry_key))
        .filter(|(visit, ticket)| *visit == scope && live.wifi_networks.iter().any(|net|
            live.wifi_saved_retry_available(*ticket, &net.bssid, Instant::now())))
        .map(|(_, ticket)| ticket);
    let forget_epoch = wifi_forget_snapshot_ready(live, bp.sys_status.visible_wifi_link()).then_some(live.wifi_receipt_epoch);
    let disconnect = live.wifi_disconnect_ticket();
    let forget_active_ticket = forget_epoch.and_then(|_| unique_wifi_index(&live.saved_wifi, |p| p.active))
        .and(disconnect);
    let connected_card = (bp.is_steam_skin() && !bp.in_game())
        .then(|| connected_wifi_card(&bp.sys_status)).flatten();
    let actions = WifiVisitActions { retry, disconnect, forget_epoch, forget_active_ticket, connected_card };
    let explicit_return = bp.settings.last_row_index.is_none() &&
        bp.focus.current.is_some() && bp.preferred == bp.focus.current &&
        bp.settings.last_focus == bp.focus.current;
    let reconcile = |id: Id| old.as_ref().and_then(|v| {
        let target = wifi_refreshed_focus(id, &v.rows, &live.wifi_networks, &live.saved_wifi);
        if let Some(previous) = v.actions.connected_card.filter(|card| card.row == id)
            && connected_card.is_none_or(|current| current.row != id)
            && (bp.focus.controller_press_on(id) || !connected_card.is_some_and(|current|
                current.association.is_some() && current.association == previous.association
                    && target == Some(current.row)))
        {
            return Some(network_details::entry_id());
        }
        target
    });
    let (target, last_target) = if bp.settings.wifi_modal.is_none() && !explicit_return {
        (bp.focus.current.and_then(&reconcile), bp.settings.last_focus.and_then(&reconcile))
    } else { (None, None) };
    // When the rail owns input, retain the semantic return row as well.
    if let Some(id) = last_target && bp.settings.last_focus != Some(id) {
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = None;
    }
    if let Some(id) = target && bp.focus.current != Some(id) {
        // A stale controller edge may not fall through to Scan or a new row.
        // A subsequent A acts on the same identity after the normal reveal.
        bp.focus.take_press();
        bp.settings.last_row_index = None;
        bp.settings.rows_paused = None;
        restore_modal_origin(bp, id);
    }
    let (press, held, release) = ctx.input(|i| (
        i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released()));
    // A pointer pressed on the previously presented layout, not on new
    // data fetched while processing this frame. Preserve the initial press
    // across multi-pass frames and all later inventory refreshes.
    let frame = ctx.cumulative_frame_nr();
    let prior_rows = old.as_ref().map_or_else(Vec::new, |v|
        if v.action_frame == frame { v.prior_rows.clone() } else { v.rows.clone() });
    let prior_actions = old.as_ref().map_or(WifiVisitActions::default(), |v|
        if v.action_frame == frame { v.prior_actions } else { v.actions });
    let prior_frame = old.as_ref().and_then(|v|
        if v.action_frame == frame { v.prior_frame } else { Some(v.action_frame) });
    let continuous = old.as_ref().is_some_and(|v|
        v.action_frame == frame || v.action_frame.checked_add(1) == Some(frame));
    let (mut pressed, pressed_frame, pressed_actions, connected_press_current) = if press {
        if old.as_ref().is_some_and(|v| v.pressed_frame == Some(frame)) {
            old.map(|v| (v.pressed, Some(frame), v.pressed_actions, v.connected_press_current)).unwrap_or_default()
        } else {
            (old.map(|v| v.rows), Some(frame), prior_actions, prior_actions.connected_card.is_some())
        }
    } else if held || release {
        old.map(|v| (v.pressed, v.pressed_frame, v.pressed_actions, v.connected_press_current)).unwrap_or_default()
    } else { (None, None, WifiVisitActions::default(), false) };
    // Keep the original connected row as a tombstone for release even after
    // losing its proof. Otherwise an old press can become a connect action.
    let connected_press_current = connected_press_current && continuous
        && pressed_actions.connected_card == actions.connected_card;
    // A disappearing/replaced row or lost authorization during a held press
    // cannot come back to life if the inventory later looks the same again.
    if let Some(pressed) = pressed.as_mut() {
        retain_wifi_forget_press(pressed, &rows, pressed_actions, actions, continuous);
    }
    // Temp data is per viewport/visit and never saved or sent.
    ctx.data_mut(|d| d.insert_temp(key, WifiVisitInventory {
        scope, rows, prior_rows, prior_frame, pressed, pressed_frame, action_frame: frame,
        actions, prior_actions, pressed_actions, connected_press_current,
    }));
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_pointer_target(ctx: &egui::Context, id: Id, origin: &WifiOrigin) -> bool {
    if !ctx.input(|i| i.pointer.primary_released()) { return true; }
    // The key getter reads viewport_id from the same Context. Do that
    // before the data transaction, even though the lookup is read-only.
    let key = wifi_inventory_key(ctx);
    ctx.data(|d| d.get_temp::<WifiVisitInventory>(key))
        .is_some_and(|v| wifi_pressed_matches(v.pressed.as_ref(), id, origin))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn activate_connected_wifi_card(
    bp: &mut BigPicture, ctx: &egui::Context, scope: RadioSettingsVisit,
    row: Id, origin: &WifiOrigin, rendered_connected: bool,
) -> bool {
    if !network_details_root(bp) || network_details_open(bp) || bp.in_game() { return true; }
    let key = wifi_inventory_key(ctx);
    // Pointer-click dispatch is separate from button A and carries a down snapshot.
    let pointer = ctx.input(|i| i.pointer.primary_released());
    let gesture = ctx.data(|d| d.get_temp::<WifiVisitInventory>(key)).map_or(
        if rendered_connected { ConnectedWifiGesture::Stale } else { ConnectedWifiGesture::Other },
        |inventory| connected_wifi_gesture(&inventory, scope, pointer, row, origin, rendered_connected),
    );
    let association = match gesture {
        ConnectedWifiGesture::Other => return false,
        ConnectedWifiGesture::Stale => None,
        ConnectedWifiGesture::Open(epoch) => {
            let current = connected_wifi_card(&bp.sys_status);
            (current.is_some_and(|card| card.row == row && card.association == Some(epoch))
                && origin.confirmed_active(&bp.sys_status.controls.wifi_networks)).then_some(epoch)
        }
    };
    if let Some(association) = association {
        let parent = WifiDetailsOrigin { scope, ap: origin.clone(), association };
        if enter_connected_wifi_details(bp, row, parent) {
            ctx.request_repaint();
            return true;
        }
    }
    // This is only a focus destination. A fresh action on the existing entry
    // can open Details, but the stale AP gesture never opens a different row.
    reveal_network_return(bp, network_details::entry_id());
    ctx.request_repaint();
    true
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_gesture_ticket(
    inventory: &WifiVisitInventory, scope: RadioSettingsVisit, pointer_release: bool,
    select: impl Fn(WifiVisitActions) -> Option<u64>,
) -> Option<u64> {
    if inventory.scope != scope { return None; }
    let live = select(inventory.actions)?;
    let presented = if pointer_release { inventory.pressed_actions } else { inventory.prior_actions };
    (select(presented) == Some(live)).then_some(live)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn wifi_current_gesture(
    ctx: &egui::Context, scope: RadioSettingsVisit, select: impl Fn(WifiVisitActions) -> Option<u64>,
) -> Option<u64> {
    let key = wifi_inventory_key(ctx);
    let release = ctx.input(|i| i.pointer.primary_released());
    ctx.data(|d| d.get_temp::<WifiVisitInventory>(key))
        .and_then(|v| wifi_gesture_ticket(&v, scope, release, select))
}

// Bind the saved profile and existing current-association lease, not a
// scan's name-derived saved_uuid hint; receipt epoch cuts local changes.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WifiForgetEvidence {
    epoch: u64,
    active_ticket: Option<u64>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_forget_evidence(
    origin: &WifiOrigin, profiles: &[net_diag::SavedWifiNetwork],
    ready: bool, epoch: u64, association: Option<u64>,
) -> Option<WifiForgetEvidence> {
    let WifiOrigin::Forget { active, .. } = origin else { return None; };
    if !ready { return None; }
    let index = origin.profile_index(profiles)?;
    let active_ticket = if *active {
        if unique_wifi_index(profiles, |p| p.active) != Some(index) { return None; }
        Some(association?)
    } else { None };
    Some(WifiForgetEvidence { epoch, active_ticket })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_forget_link_authorized(link: default_network_details::Wifi) -> bool {
    // Unknown/connecting observations project saved rows as inactive. They
    // are not proof that a formerly active connection has been disconnected.
    matches!(link, default_network_details::Wifi::Connected
        | default_network_details::Wifi::Disconnected | default_network_details::Wifi::Blocked)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn wifi_forget_snapshot_ready(live: &crate::bigpicture::system::Controls, link: default_network_details::Wifi) -> bool {
    !live.unavailable && !live.loading && !live.wifi_busy && !live.pending_radio
        && !live.wifi_read_pending() && wifi_forget_link_authorized(link)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn observed_wifi_forget(origin: &WifiOrigin, live: &crate::bigpicture::system::Controls,
    link: default_network_details::Wifi) -> Option<WifiForgetEvidence>
{
    wifi_forget_evidence(origin, &live.saved_wifi, wifi_forget_snapshot_ready(live, link),
        live.wifi_receipt_epoch, live.wifi_disconnect_ticket())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn retain_wifi_forget_press(pressed: &mut WifiInventory, live: &WifiInventory,
    original: WifiVisitActions, current: WifiVisitActions, continuous: bool,
) {
    pressed.retain(|(id, origin)| {
        let WifiOrigin::Forget { active, .. } = origin else { return true; };
        continuous && original.forget_epoch.is_some() && original.forget_epoch == current.forget_epoch
            && (!*active || original.forget_active_ticket.is_some()
                && original.forget_active_ticket == current.forget_active_ticket)
            && wifi_pressed_matches(Some(live), *id, origin)
    });
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_forget_presented(
    inventory: &WifiVisitInventory, scope: RadioSettingsVisit, pointer_release: bool,
    id: Id, origin: &WifiOrigin, evidence: WifiForgetEvidence,
) -> bool {
    let presented = if pointer_release { inventory.pressed.as_ref() }
        else { Some(&inventory.prior_rows) };
    matches!(origin, WifiOrigin::Forget { .. })
        && (pointer_release || inventory.prior_frame.and_then(|f| f.checked_add(1)) == Some(inventory.action_frame))
        && inventory.scope == scope && wifi_pressed_matches(presented, id, origin)
        && wifi_pressed_matches(Some(&inventory.rows), id, origin)
        && wifi_gesture_ticket(inventory, scope, pointer_release, |a| a.forget_epoch)
            == Some(evidence.epoch)
        && evidence.active_ticket.is_none_or(|ticket|
            wifi_gesture_ticket(inventory, scope, pointer_release, |a| a.forget_active_ticket) == Some(ticket))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn current_wifi_forget_presented(ctx: &egui::Context, scope: RadioSettingsVisit,
    id: Id, origin: &WifiOrigin, evidence: WifiForgetEvidence,
) -> bool {
    let key = wifi_inventory_key(ctx);
    let release = ctx.input(|i| i.pointer.primary_released());
    ctx.data(|d| d.get_temp::<WifiVisitInventory>(key))
        .is_some_and(|v| wifi_forget_presented(&v, scope, release, id, origin, evidence))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) struct WifiForgetInput {
    prior: Option<(u64, Rect, bool)>,
    pointer_idle: bool,
    pointer_press: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiForgetInput {
    fn confirm(&mut self, frame: u64, rect: Rect, focused: bool, controller: bool,
        pressed: bool, down: bool, released: bool, inside: bool, clicked: bool) -> bool
    {
        // Opening/sizing/repeated pass is never fresh confirmation.
        if self.prior.is_some_and(|(previous, _, _)| previous == frame) { return false; }
        let continuous = self.prior.is_some_and(|(previous, bounds, _)|
            previous.checked_add(1) == Some(frame) && bounds == rect);
        let prior_focus = self.prior.is_some_and(|(_, _, focused)| focused);
        if !continuous { self.pointer_idle = false; self.pointer_press = false; }
        if pressed { self.pointer_press = continuous && self.pointer_idle && inside; }
        let pointer = continuous && released && self.pointer_press && inside && clicked;
        let pad = continuous && controller && focused && prior_focus && !pressed && !down && !released;
        if released { self.pointer_press = false; }
        if !pressed && !down && !released { self.pointer_idle = true; self.pointer_press = false; }
        self.prior = Some((frame, rect, focused));
        pointer || pad
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) enum WifiModalState {
    Connect {
        ssid: String,
        security: net_diag::WifiSecurity,
        hidden: bool,
        psk: String,
        scope: RadioSettingsVisit,
        /// `0` = SSID field (for hidden networks), `1` = Password field.
        active_field: u8,
        osk_open: bool,
        open_network: bool,
        origin: WifiOrigin,
        scan_epoch: Option<u64>,
        // Retrying a saved AP carries the exact previous failed submission.
        manual_retry: Option<u64>,
        // A job receipt arrives asynchronously; never lose the field contents on rejection.
        submitted_at: Option<(Instant, u64)>,
        show_psk: bool,
        error: Option<String>,
    },
    ForgetConfirm {
        origin: WifiOrigin,
        scope: RadioSettingsVisit,
        evidence: WifiForgetEvidence,
        input: WifiForgetInput,
        /// Default `false` (Cancel-default safety).
        focus_confirm: bool,
    },
}

pub(super) struct BtPairModal {
    prompt: bluez_manager::BtPasskeyPrompt,
    fresh: bool,
    pointer_armed: bool,
    review: BtPairReviewInput,
}

impl BtPairModal {
    fn new(prompt: bluez_manager::BtPasskeyPrompt) -> Self {
        Self { prompt, fresh: true, pointer_armed: false, review: BtPairReviewInput::default() }
    }
}

#[derive(Clone, Debug)]
pub(super) struct EjectConfirmState {
    pub(super) drive_id: String,
    pub(super) drive_label: String,
    pub(super) mount_point: PathBuf,
    pub(super) kind: local::storage_ops::StorageDriveKind,
    /// Default `false` (Cancel-default safety).
    pub(super) focus_confirm: bool,
    pub(super) error: Option<String>,
}

impl SettingsState {
    pub(super) fn cancel_bt_pair(&mut self) {
        self.bt_forget_confirm = None;
        self.bt_pair_origin = None;
        if let Some(session) = self.bt_pair_session.take() {
            if let Some(modal) = self.bt_pair_modal.take() {
                session.answer_cancelled(modal.prompt.id);
            }
            session.cancel();
        }
        self.bt_pair_modal = None;
    }
}

pub(super) fn current_wake_epoch() -> u64 {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        crate::odin_resume::recovery::global_wake_epoch()
    }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    {
        0
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SystemGroup { Updates, ClientPackage, BetaParticipation, Clock, Maintenance, Device }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl SystemGroup {
    pub(super) fn title(self) -> &'static str {
        self.title_for(i18n::language())
    }

    fn title_for(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::Updates => t!("Updates", @lang lang),
            Self::ClientPackage => t!("Client update package", @lang lang),
            Self::BetaParticipation => t!("Beta Participation", @lang lang),
            Self::Clock => t!("System Settings", @lang lang),
            Self::Maintenance => t!("Aurora maintenance", @lang lang),
            Self::Device => t!("Device and build information", @lang lang),
        }
    }
}

// Compatibility projection for tests of the normal (no QA action) layout.
#[cfg(test)]
pub(super) fn system_update_summary_rows(
    device: Vec<Row>, legacy_before: usize, policy: Row, manual: [Row; 5], steam_launcher: bool, gap2_system: bool,
) -> Vec<Row> {
    update_summary_with_rehearsal(device, legacy_before, policy, manual, steam_launcher, gap2_system, Vec::new())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn update_summary_with_rehearsal(
    mut device: Vec<Row>, legacy_before: usize, policy: Row, manual: [Row; 5],
    steam_launcher: bool, gap2_system: bool, rehearsal: Vec<Row>,
) -> Vec<Row> {
    let [repo, branch, archive, pending, system_owner] = manual;
    if steam_launcher {
        // Present existing read-only records instead of implying SteamOS
        // update actions or treating a package source as an update channel.
        let mut grouped = vec![
            Row::SystemGroupHeading { group: SystemGroup::Updates },
            policy,
            system_owner,
        ];
        grouped.extend(rehearsal);
        // Package state belongs with client updates, not below hardware diagnostics.
        // Move the two existing facts; never duplicate them or expose an install button.
        let late_package = if gap2_system {
            grouped.extend([Row::SystemGroupHeading { group: SystemGroup::ClientPackage }, archive, pending]);
            None
        } else {
            Some([archive, pending])
        };
        grouped.push(Row::SystemGroupHeading { group: SystemGroup::Device });
        grouped.append(&mut device);
        grouped.extend([repo, branch]);
        if let Some(package) = late_package { grouped.extend(package); }
        grouped
    } else {
        let at = legacy_before.min(device.len());
        device.splice(at..at, std::iter::once(policy).chain(rehearsal));
        device.extend([repo, branch, archive, pending, system_owner]);
        device
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn rehearsal_receipt(ok: bool) -> &'static str {
    if ok { t!("Temporary rollback verified") } else { t!("Temporary rollback not verified") }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn activate_update_rehearsal(ctx: &egui::Context, id: egui::Id, run: fn() -> std::io::Result<()>) -> Action {
    let ok = run().is_ok();
    ctx.data_mut(|d| d.insert_temp(id, ok));
    Action::Toast(rehearsal_receipt(ok).into())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn update_rehearsal_rows(
    ctx: &egui::Context, enabled: bool, in_game: bool, demo: bool, run: fn() -> std::io::Result<()>,
) -> Vec<Row> {
    if !enabled || in_game || demo { return Vec::new(); }
    let id = egui::Id::new("bp-system-update-rehearsal-result");
    let mut rows = vec![Row::Button {
        key: "sys-update-rehearsal".into(), icon: icons::REFRESH,
        label: t!("Test interrupted update recovery in a temporary folder").into(),
        danger: false, checked: false,
        act: act(move |bp, f, ctx| {
            // A queued controller action must not survive switching to a game/demo.
            if !bp.in_game() && !f.app.demo {
                f.actions.push(activate_update_rehearsal(ctx, id, run));
            }
        }),
    }];
    if let Some(ok) = ctx.data(|d| d.get_temp::<bool>(id)) {
        rows.push(Row::Info { label: rehearsal_receipt(ok).into(), value: String::new() });
    }
    rows
}

#[cfg(test)]
#[test]
fn update_rehearsal_is_opt_in_and_receipts_are_session_only() {
    let ctx = egui::Context::default();
    let success = || Ok(());
    for (enabled, game, demo) in [(false, false, false), (true, true, false), (true, false, true)] {
        assert!(update_rehearsal_rows(&ctx, enabled, game, demo, success).is_empty());
    }
    let rows = update_rehearsal_rows(&ctx, true, false, false, success);
    assert!(matches!(&rows[..], [Row::Button { key, label, .. }] if key == "sys-update-rehearsal"
        && label == t!("Test interrupted update recovery in a temporary folder")));
    let id = egui::Id::new("bp-system-update-rehearsal-result");
    for (run, expected) in [
        (success as fn() -> std::io::Result<()>, true),
        ((|| Err(std::io::Error::other("fixture rejected"))) as fn() -> std::io::Result<()>, false),
    ] {
        assert!(matches!(activate_update_rehearsal(&ctx, id, run), Action::Toast(msg) if msg == rehearsal_receipt(expected)));
        assert_eq!(ctx.data(|d| d.get_temp::<bool>(id)), Some(expected));
        let rows = update_rehearsal_rows(&ctx, true, false, false, run);
        assert!(matches!(&rows[..], [Row::Button { .. }, Row::Info { label, .. }] if label == rehearsal_receipt(expected)));
    }
    assert!(update_rehearsal_rows(&ctx, false, false, false, success).is_empty());
}

// Exercise the same runner used by the live Odin settings button, without frame,
// network, updater installation, device access or a process-global env change.
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn odin_update_rehearsal_button_runs_isolated_fixture() {
    let ctx = egui::Context::default();
    let run = crate::updater::run_isolated_update_recovery_rehearsal;
    let rows = update_rehearsal_rows(&ctx, true, false, false, run);
    assert!(matches!(rows.as_slice(), [Row::Button { .. }]));
    let id = egui::Id::new("bp-system-update-rehearsal-result");
    assert!(matches!(activate_update_rehearsal(&ctx, id, run), Action::Toast(msg) if msg == rehearsal_receipt(true)));
    assert!(matches!(update_rehearsal_rows(&ctx, true, false, false, run).as_slice(),
        [Row::Button { .. }, Row::Info { label, .. }] if label == rehearsal_receipt(true)));
}

// Gap2: session-only clock zone. Offsets are explicitly fixed, not claims
// about a city's future DST rules. Index zero always delegates to the OS.
const GAP2_CLOCK_ZONES: [(&str, &str, Option<i16>); 6] = [
    ("Follow system", "跟随系统", None),
    ("UTC", "协调世界时 (UTC)", Some(0)),
    ("UTC+06:30 Yangon", "UTC+06:30 仰光", Some(390)),
    ("UTC+07:00 Bangkok", "UTC+07:00 曼谷", Some(420)),
    ("UTC+08:00 Beijing", "UTC+08:00 北京", Some(480)),
    ("UTC+08:00 Singapore", "UTC+08:00 新加坡", Some(480)),
];

pub(super) fn gap2_clock_at(zone: usize, seconds: u64) -> Option<String> {
    let offset = i64::from(GAP2_CLOCK_ZONES.get(zone)?.2?);
    let minute = (((seconds / 60) % 1440) as i64 + offset).rem_euclid(1440);
    Some(format!("{:02}:{:02}", minute / 60, minute % 60))
}

// App-owned presentation preferences, never host clock/time-zone settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct SteamClockPreference {
    version: u8,
    use_24h: bool,
    zone: usize,
}

impl Default for SteamClockPreference {
    fn default() -> Self { Self { version: 1, use_24h: true, zone: 0 } }
}

fn steam_system_text(en: &'static str, fr: &'static str, es: &'static str, ru: &'static str, zh: &'static str) -> &'static str {
    steam_system_text_for(i18n::language(), en, fr, es, ru, zh)
}

fn steam_system_text_for(lang: i18n::Lang, en: &'static str, fr: &'static str, es: &'static str, ru: &'static str, zh: &'static str) -> &'static str {
    match lang {
        i18n::Lang::English => en,
        i18n::Lang::French => fr,
        i18n::Lang::Spanish => es,
        i18n::Lang::Russian => ru,
        i18n::Lang::SimplifiedChinese => zh,
    }
}

// Match the client config directory and the established isolated preview root.
// If project directories are unavailable, do not guess a write target.
fn steam_system_config_path(name: &str) -> Option<std::path::PathBuf> {
    if let Some(root) = client::store::preview_root() { return Some(root.join(name)); }
    directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust").map(|d| d.config_dir().join(name))
}

fn steam_read_small_regular(path: &std::path::Path, limit: u64) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, Read};
    if let Some(parent) = path.parent() {
        if !std::fs::symlink_metadata(parent)?.is_dir() {
            return Err(Error::new(ErrorKind::InvalidInput, "non-directory config root"));
        }
    }
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(Error::new(ErrorKind::InvalidData, "not a bounded regular file"));
    }
    let file = std::fs::File::open(path)?;
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit { return Err(Error::new(ErrorKind::InvalidData, "file too large")); }
    Ok(text)
}

fn decode_steam_clock(text: &str) -> Option<SteamClockPreference> {
    let pref: SteamClockPreference = serde_json::from_str(text).ok()?;
    (pref.version == 1 && pref.zone < GAP2_CLOCK_ZONES.len()).then_some(pref)
}

fn load_steam_clock(path: &std::path::Path) -> std::io::Result<SteamClockPreference> {
    decode_steam_clock_readback(steam_read_small_regular(path, 4096))
}

fn decode_steam_clock_readback(read: std::io::Result<String>) -> std::io::Result<SteamClockPreference> {
    match read {
        Ok(text) => decode_steam_clock(&text).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid launcher clock preference")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SteamClockPreference::default()),
        Err(e) => Err(e),
    }
}

fn steam_clock_path() -> Option<std::path::PathBuf> { steam_system_config_path("launcher_clock.json") }

fn steam_clock_storage_writable(path: &std::path::Path) -> bool {
    use std::io::ErrorKind;
    let file_ok = match std::fs::symlink_metadata(path) {
        Ok(m) => m.is_file() && !m.permissions().readonly(),
        Err(e) => e.kind() == ErrorKind::NotFound,
    };
    let parent_ok = path.parent().is_some_and(|p| match std::fs::symlink_metadata(p) {
        Ok(m) => m.is_dir() && !m.permissions().readonly(),
        Err(e) => e.kind() == ErrorKind::NotFound,
    });
    file_ok && parent_ok
}

// The runtime fallback is not evidence that the preference is readable.
// A corrupt/denied/unknown path may keep the clock running, but it cannot
// produce a selected zone or a displayed ON/OFF value in Settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SteamClockReadback {
    preference: SteamClockPreference,
    known: bool,
    writable: bool,
}

impl SteamClockReadback {
    fn confirmed(preference: SteamClockPreference, writable: bool) -> Self {
        Self { preference, known:true, writable }
    }

    fn refresh(&mut self, loaded: Option<(SteamClockPreference,bool)>) {
        if let Some((preference,writable))=loaded {
            *self=Self::confirmed(preference,writable);
        } else {
            // Keep the last runtime fallback, but withdraw its settings
            // authority until a successful readback confirms a value.
            self.known=false;
            self.writable=false;
        }
    }

    fn can_edit(self, shown: SteamClockPreference) -> bool {
        self.known && self.writable && self.preference==shown
    }
}

#[cfg(not(test))]
fn read_steam_clock_state() -> Option<(SteamClockPreference,bool)> {
    let path=steam_clock_path()?;
    let preference=load_steam_clock(&path).ok()?;
    Some((preference,steam_clock_storage_writable(&path)))
}

// Rendering the header only needs the process cache. Settings may obtain one
// fresh receipt on entry, or retry a previously unconfirmed/read-only source.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClockAccess { Cached, Enter, Paint }

#[derive(Default)]
struct SteamClockCache {
    state: SteamClockReadback,
    last_read: Option<Instant>,
}

impl SteamClockCache {
    fn sample(&mut self, access: ClockAccess, now: Instant,
        read: impl FnOnce() -> Option<(SteamClockPreference, bool)>) -> SteamClockReadback {
        let due = self.last_read.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(2));
        if self.last_read.is_none() || access == ClockAccess::Enter
            || (access == ClockAccess::Paint && !self.state.writable && due) {
            self.last_read = Some(now);
            self.state.refresh(read());
        }
        self.state
    }
}

#[cfg(test)]
fn read_steam_clock_state() -> Option<(SteamClockPreference, bool)> {
    // Generic UI unit tests never load a real user's clock data.
    Some((SteamClockPreference::default(), true))
}

fn steam_clock_cache() -> &'static std::sync::Mutex<SteamClockCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<SteamClockCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn sampled_steam_clock(access: ClockAccess) -> SteamClockReadback {
    steam_clock_cache().lock().unwrap_or_else(|e| e.into_inner())
        .sample(access, Instant::now(), read_steam_clock_state)
}

fn steam_clock_preference() -> SteamClockReadback {
    sampled_steam_clock(ClockAccess::Cached)
}

impl BigPicture {
    /// Read the launcher hour cycle without changing the host clock or time zone.
    pub(crate) fn launcher_clock_uses_24h() -> bool {
        steam_clock_preference().preference.use_24h
    }
}

fn save_steam_clock_at(path: &std::path::Path, previous: SteamClockPreference, next: SteamClockPreference) -> bool {
    // Do not overwrite an unreadable/invalid file or a changed external value.
    if !steam_clock_storage_writable(path) || load_steam_clock(path).ok() != Some(previous) { return false; }
    let Ok(json) = serde_json::to_string(&next) else { return false; };
    if decode_steam_clock(&json) != Some(next) { return false; }
    if crate::bigpicture::system::display_ergonomics::save_json_atomic_private(path, &json).is_err() {
        return false;
    }
    load_steam_clock(path).ok() == Some(next)
}

#[cfg(not(test))]
fn persist_steam_clock(shown: SteamClockPreference, next: SteamClockPreference) -> bool {
    let mut cache = steam_clock_cache().lock().unwrap_or_else(|e| e.into_inner());
    let state = &mut cache.state;
    let Some(path) = steam_clock_path() else { state.refresh(None); return false; };
    if !state.can_edit(shown) { return false; }
    if !steam_clock_storage_writable(&path) { state.refresh(None); return false; }
    // Ensure the app's own private config directory only on explicit mutation.
    if path.parent() != Some(client::store::config_dir().as_path()) { state.refresh(None); return false; }
    if !save_steam_clock_at(&path, state.preference, next) {
        state.refresh(None);
        return false;
    }
    *state = SteamClockReadback::confirmed(next,true);
    true
}

// Generic UI unit tests must not write a production profile; persistence itself
// is exercised through save_steam_clock_at with an isolated temporary path.
#[cfg(test)]
fn persist_steam_clock(_: SteamClockPreference, _: SteamClockPreference) -> bool { false }

// Rail navigation can leave System without changing the Settings page epoch.
fn steam_clock_settings_access(bp: &mut BigPicture, ctx: &egui::Context) -> ClockAccess {
    let viewport = ctx.viewport_id();
    if viewport != egui::ViewportId::ROOT { return ClockAccess::Cached; }
    let key = egui::Id::new(("native-system-clock-visit", viewport));
    if !listed_dropdown_root(bp) || bp.in_game() || bp.settings.section != SYSTEM
        || !crate::bigpicture::handoff::focused(ctx) {
        ctx.data_mut(|data| data.remove::<(u64, u64, u64)>(key));
        return ClockAccess::Cached;
    }
    let now = (bp.page_focus_epoch, bp.page_since.to_bits(), ctx.cumulative_frame_nr());
    let entered = ctx.data_mut(|data| {
        let same = data.get_temp::<(u64, u64, u64)>(key).is_some_and(|(page, since, frame)|
            (page, since) == (now.0, now.1) && (frame == now.2 || frame.checked_add(1) == Some(now.2)));
        data.insert_temp(key, now);
        !same
    });
    if !entered { return ClockAccess::Paint; }
    // Do not let a queued choice from a prior visit act on the new receipt,
    // even if the labels and selected zone happen to be identical.
    let zone = Id::unique(("bp-set-row", SYSTEM, "sys-launcher-clock-zone"));
    if bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin, _)|
        (origin.section, origin.row) == (SYSTEM, zone)) {
        let _ = bp.settings.listed_dropdown.close(ctx);
        restore_listed_choice(bp, SYSTEM, zone);
    }
    ClockAccess::Enter
}

fn steam_clock_unknown_note() -> &'static str {
    steam_system_text("Launcher preference unavailable; system time is unchanged.",
        "Préférence Aurora indisponible ; l’heure système ne change pas.",
        "Preferencia Aurora no disponible; la hora del sistema no cambia.",
        "Настройка Aurora недоступна; системное время не меняется.",
        "启动器偏好不可用；系统时间不变。")
}

fn steam_clock_note(available: bool) -> &'static str {
    if !available {
        return steam_system_text("Launcher preference read-only; system time is unchanged.",
            "Préférence Aurora en lecture seule ; l’heure système ne change pas.",
            "Preferencia Aurora de solo lectura; la hora del sistema no cambia.",
            "Настройка Aurora доступна только для чтения; системное время не меняется.",
            "启动器偏好只读；系统时间不变。");
    }
    steam_system_text("Saved in Aurora only; system time is unchanged.",
        "Enregistré dans Aurora uniquement ; l’heure système ne change pas.",
        "Guardado solo en Aurora; la hora del sistema no cambia.",
        "Сохраняется только в Aurora; системное время не меняется.",
        "仅保存在 Aurora，不更改系统时间。")
}
fn apply_steam_clock(f: &mut Frame, ctx: &egui::Context, shown: SteamClockPreference, next: SteamClockPreference) {
    if f.app.demo || !persist_steam_clock(shown,next) {
        f.actions.push(Action::Toast(t!("Action failed").into()));
    }
    ctx.request_repaint();
}

fn steam_clock_text(hm: &str, use_24h: bool) -> Option<String> {
    let (h, m) = hm.split_once(':')?;
    let hour: u8 = h.parse().ok()?;
    let minute: u8 = m.parse().ok()?;
    if hour > 23 || minute > 59 { return None; }
    if use_24h { return Some(format!("{hour:02}:{minute:02}")); }
    let suffix = if hour < 12 { t!("AM") } else { t!("PM") };
    Some(format!("{}:{minute:02} {suffix}", (hour + 11) % 12 + 1))
}

fn steam_launcher_clock_text(
    pref: SteamClockPreference,
    system_hm: &str,
    utc_seconds: impl FnOnce() -> Option<u64>,
) -> Option<String> {
    if pref.zone == 0 {
        // Both formats share the same live system projection. In particular,
        // 12-hour mode must not replace an expired/wake-invalidated reading
        // with a separate localtime conversion using stale timezone rules.
        return if pref.use_24h { None } else { steam_clock_text(system_hm, false) };
    }
    steam_clock_text(&gap2_clock_at(pref.zone, utc_seconds()?)?, pref.use_24h)
}

impl SettingsState {
    pub(super) fn insert_gap2_launcher_timezone(&self, rows: &mut Vec<Row>) {
        let state = steam_clock_preference();
        insert_gap2_clock_row(rows, || steam_launcher_timezone_readback(state));
    }

    pub(in crate::bigpicture) fn gap2_session_clock(&self, system_hm: &str) -> Option<String> {
        let pref = steam_clock_preference().preference;
        steam_launcher_clock_text(pref, system_hm, || {
            Some(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
        })
    }
}

/// Anchor to the device section's stable identity, not its translated title
/// or ordinal. Earlier update/package groups may grow without moving the clock.
pub(super) fn gap2_system_clock_slot(rows: &[Row]) -> usize {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(i) = rows.iter().position(|row| matches!(row, Row::SystemGroupHeading { group: SystemGroup::Device })) {
        return i;
    }
    1.min(rows.len())
}

fn insert_gap2_clock_row(rows: &mut Vec<Row>, row: impl FnOnce() -> Row) {
    if rows.iter().any(|r| match r {
        Row::Choice { key, .. } => key == "sys-launcher-clock-zone",
        Row::Info { label, .. } => label == t!("Launcher clock time zone"),
        _ => false,
    }) { return; }
    let i = gap2_system_clock_slot(rows);
    rows.insert(i, row());
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if matches!(rows.get(i + 1), Some(Row::SystemGroupHeading { group: SystemGroup::Device })) {
        rows.insert(i, Row::SystemGroupHeading { group: SystemGroup::Clock });
    }
}

pub(super) fn insert_gap2_clock(rows: &mut Vec<Row>, zone: usize) {
    insert_gap2_clock_row(rows, || gap2_timezone_row(zone));
}

pub(super) fn gap2_timezone_row(current: usize) -> Row {
    steam_persisted_timezone_row(SteamClockPreference { zone: current, ..SteamClockPreference::default() }, true)
}

fn steam_clock_unknown_row(label: &str) -> Row {
    Row::Info { label:label.into(),value:format!("{} · {}",t!("Unknown"),steam_clock_unknown_note()) }
}

fn steam_launcher_timezone_readback(state: SteamClockReadback) -> Row {
    if state.known { steam_launcher_only_timezone_row(state.preference) }
    else { steam_clock_unknown_row(t!("Launcher clock time zone")) }
}

fn steam_launcher_only_timezone_row(pref: SteamClockPreference) -> Row {
    let i = pref.zone.min(GAP2_CLOCK_ZONES.len() - 1);
    Row::Info {
        label: t!("Launcher clock time zone").into(),
        value: format!("{} · {}", i18n::tr(GAP2_CLOCK_ZONES[i].0), t!("Available in the launcher")),
    }
}

type Receipts = std::sync::Mutex<std::collections::VecDeque<Result<String, String>>>;
static BT_RECEIPTS: Receipts = std::sync::Mutex::new(std::collections::VecDeque::new());
#[cfg(target_os = "linux")]
static AUDIO_JOB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[cfg(target_os = "linux")]
static BT_JOB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn receipt(queue: &Receipts, result: Result<String, String>) {
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() == 8 { q.pop_front(); }
    q.push_back(result);
}

fn drain_receipts(f: &mut Frame, queue: &Receipts) -> bool {
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    let changed = !q.is_empty();
    for item in q.drain(..) {
        let msg = item.unwrap_or_else(|e| format!("{}: {}", t!("Action failed"), e));
        let msg = msg.chars().filter(|c| !c.is_control()).take(200).collect::<String>();
        f.actions.push(Action::Toast(msg));
    }
    changed
}

#[cfg(target_os = "linux")]
async fn host_output(tool: &str, args: &[String]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(tool);
    cmd.args(args).env("LC_ALL", "C").stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(4), cmd.output()).await
        .map_err(|_| format!("{tool}: timed out"))?.map_err(|e| format!("{tool}: {e}"))?;
    if !out.status.success() {
        let detail: String = String::from_utf8_lossy(&out.stderr).trim().chars().take(120).collect();
        return Err(format!("{tool}: {} {detail}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "linux")]
async fn read_rfkill() -> Vec<bluez_manager::RfkillEntry> {
    host_output("rfkill", &["list".into()]).await.ok()
        .map(|s| bluez_manager::parse_rfkill_list(&s)).unwrap_or_default()
}


fn steam_persisted_timezone_row(pref: SteamClockPreference, available: bool) -> Row {
    let i = pref.zone.min(GAP2_CLOCK_ZONES.len() - 1);
    let labels = GAP2_CLOCK_ZONES.map(|(en, _, _)| i18n::tr(en));
    if !available {
        return Row::Info {
            label: t!("Launcher clock time zone").into(),
            value: format!("{} · {}", labels[i], steam_clock_note(false)),
        };
    }
    choice("sys-launcher-clock-zone", t!("Launcher clock time zone"), steam_clock_note(true),
        labels[i].into(), i == 0, i + 1 == labels.len(), menu_step(labels, Some(i),
            move |bp, f, ctx, change| {
                if bp.in_game() || bp.page() != Page::Settings || bp.settings.section != SYSTEM { return; }
                let state = steam_clock_preference();
                if !state.can_edit(pref) { return; }
                let mut next=state.preference;
                next.zone = change.index(GAP2_CLOCK_ZONES.len(), next.zone);
                apply_steam_clock(f, ctx, pref,next);
            }))
}

// System's actual registered rows are one semantic vertical column. Group
// headings are visual only; their larger gaps must not send Down/Up to the rail.
pub(super) fn system_vertical_row(
    rows: &[Id], source: Id, dir: Dir, retired_index: Option<usize>,
) -> Option<Id> {
    if !matches!(dir, Dir::Up | Dir::Down) { return None; }
    let unique = |id: Id| rows.iter().filter(|&&row| row == id).count() == 1;
    let index = if let Some(index) = rows.iter().position(|&row| row == source) {
        if !unique(source) { return None; }
        match dir {
            Dir::Up => index.saturating_sub(1),
            Dir::Down => (index + 1).min(rows.len() - 1),
            _ => unreachable!(),
        }
    } else {
        // The old row vanished between passes. Restore its ordered position,
        // not a second directional step or a nonexistent action target.
        retired_index?.min(rows.len().checked_sub(1)?)
    };
    rows.get(index).copied().filter(|&id| unique(id))
}

#[test]
fn w50_system_vertical_rows_follow_current_registered_order() {
    let [a, b, c, d] = ["a", "b", "c", "d"].map(Id::new);
    assert_eq!(system_vertical_row(&[a,b,c,d], a, Dir::Down, None), Some(b));
    assert_eq!(system_vertical_row(&[a,b,c,d], b, Dir::Down, None), Some(c));
    assert_eq!(system_vertical_row(&[a,b,c,d], c, Dir::Up, None), Some(b));
    assert_eq!(system_vertical_row(&[a,b,c,d], a, Dir::Up, None), Some(a));
    assert_eq!(system_vertical_row(&[a,b,c,d], d, Dir::Down, None), Some(d));
    assert_eq!(system_vertical_row(&[a,b,c,d], c, Dir::Left, None), None);
    assert_eq!(system_vertical_row(&[a,b,c,d], c, Dir::Right, None), None);
    assert_eq!(system_vertical_row(&[a,c,b,d], a, Dir::Down, Some(0)), Some(c));
    assert_eq!(system_vertical_row(&[a,c,d], b, Dir::Down, Some(1)), Some(c));
    assert_eq!(system_vertical_row(&[a,c], d, Dir::Down, Some(3)), Some(c));
    assert_eq!(system_vertical_row(&[a,c], b, Dir::Down, None), None);
    assert_eq!(system_vertical_row(&[], b, Dir::Down, Some(1)), None);
    assert_eq!(system_vertical_row(&[a,b,b,c], a, Dir::Down, None), None);
    assert_eq!(system_vertical_row(&[a,b,b,c], b, Dir::Down, Some(1)), None);
}

fn system_identity_labels(lang: i18n::Lang) -> [&'static str; 3] {
    [t!("OS Version", @lang lang), t!("Kernel", @lang lang), t!("Mesa Driver", @lang lang)]
}

fn steam_system_booted_version_label(lang: i18n::Lang) -> &'static str {
    steam_system_text_for(lang, "Booted OS version", "Version du système démarré",
        "Versión del sistema iniciado", "Версия загруженной ОС", "已启动的系统版本")
}

fn steam_system_identity_rows(
    hw: Option<&HardwareProbeSnapshot>, installed: Option<&str>, lang: i18n::Lang,
) -> Vec<(&'static str, String)> {
    let labels = system_identity_labels(lang);
    let unknown = t!("Unknown", @lang lang);
    let (os, separate_booted) = hw.map_or_else(
        || (installed.map(str::trim).unwrap_or_default().to_owned(), None),
        |hw| hw.system.os_identity_details(installed),
    );
    let value_or_unknown = |value: &str| {
        if value.trim().is_empty() { unknown.to_owned() } else { value.to_owned() }
    };
    let mut rows = vec![
        (labels[0], value_or_unknown(&os)),
        (labels[1], value_or_unknown(hw.map_or("", |hw| hw.system.kernel_release.as_str()))),
        (labels[2], value_or_unknown(hw.map_or("", |hw| hw.system.mesa_driver.as_str()))),
    ];
    if let Some(version) = separate_booted {
        rows.insert(1, (steam_system_booted_version_label(lang), version.to_owned()));
    }
    rows
}

pub(super) fn steam_device_sample_labels(lang: i18n::Lang) -> [&'static str; 2] {
    [
        steam_system_text_for(lang, "Measured CPU clock", "Fréquence CPU mesurée",
            "Frecuencia medida de CPU", "Измеренная частота ЦП", "实测 CPU 频率"),
        steam_system_text_for(lang, "Total RAM", "RAM totale", "RAM total", "Объём ОЗУ", "内存总量"),
    ]
}

/// Report measured online-core clocks, not a policy cap. Keep kHz precision
/// from the worker while avoiding meaningless zeros in the displayed MHz.
fn device_cpu_clock_text(range: Option<(u64, u64)>) -> Option<String> {
    let (lo, hi) = range?;
    if lo < 1_000_000 || hi > 10_000_000_000 || lo > hi || lo % 1_000 != 0 || hi % 1_000 != 0 {
        return None;
    }
    let mhz = |hz: u64| {
        let whole = hz / 1_000_000;
        let fraction = (hz / 1_000) % 1_000;
        if fraction == 0 { whole.to_string() } else {
            format!("{whole}.{fraction:03}").trim_end_matches('0').to_owned()
        }
    };
    Some(if lo == hi { format!("{} MHz", mhz(lo)) } else { format!("{}–{} MHz", mhz(lo), mhz(hi)) })
}

fn steam_device_sample_rows(lang: i18n::Lang, cpu: Option<(u64, u64)>, ram: Option<u32>) -> [Row; 2] {
    let values = [device_cpu_clock_text(cpu), ram.filter(|&mib| mib > 0).map(|mib| format!("{mib} MiB"))];
    let [cpu_label, ram_label] = steam_device_sample_labels(lang);
    let [cpu_value, ram_value] = values;
    let info = |label: &str, value: Option<String>| Row::Info {
        label: label.into(), value: value.unwrap_or_else(|| t!("Unknown", @lang lang).to_owned()),
    };
    [info(cpu_label, cpu_value), info(ram_label, ram_value)]
}

fn current_device_sample_rows(ctx: &egui::Context, now: Instant, wake: u64) -> [Row; 2] {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (cpu, ram) = {
        let (cpu, ram) = crate::bigpicture::system::SystemStatus::cached_device_facts(now, wake);
        // Do not restamp a reading on redraw. Drop independently at the
        // earliest remaining original lifetime, even with no other UI input.
        if let Some(left) = cpu.map(|(_, ttl)| ttl).into_iter().chain(ram.map(|(_, ttl)| ttl)).min() {
            ctx.request_repaint_after(left);
        }
        (cpu.map(|(range, _)| range), ram.map(|(total, _)| total))
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (cpu, ram) = { let _ = (ctx, now, wake); (None, None) };
    steam_device_sample_rows(i18n::language(), cpu, ram)
}

// Show observed device facts. Package/build diagnostics remain available in the other skin.
#[cfg(test)]
fn steam_system_controls(
    pref: SteamClockPreference, clock_available: bool, hw: Option<&HardwareProbeSnapshot>, updates: update_channels::UpdateRows,
) -> Vec<Row> {
    steam_system_controls_readback(SteamClockReadback::confirmed(pref,clock_available),hw,updates)
}

fn steam_system_controls_readback(
    clock: SteamClockReadback, hw: Option<&HardwareProbeSnapshot>, updates: update_channels::UpdateRows,
) -> Vec<Row> {
    let info = |label: &str, value: &str| Row::Info { label: label.into(), value: value.into() };
    let mut rows = vec![interface_language_row(true)];
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    rows.push(Row::SystemGroupHeading { group: SystemGroup::Updates });
    rows.extend(updates.updates);
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    rows.push(Row::SystemGroupHeading { group: SystemGroup::BetaParticipation });
    rows.extend(updates.beta);
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    rows.push(Row::SystemGroupHeading { group: SystemGroup::Clock });
    if clock.known {
        let pref=clock.preference;
        rows.push(toggle_enabled("sys-clock-24h", t!("24-hour clock"), steam_clock_note(clock.writable),
            pref.use_24h, clock.writable, act(move |bp, f, ctx| {
                if bp.in_game() || bp.page() != Page::Settings || bp.settings.section != SYSTEM { return; }
                let state=steam_clock_preference();
                if !state.can_edit(pref) { return; }
                let mut next=state.preference;
                next.use_24h = !next.use_24h;
                apply_steam_clock(f, ctx, pref,next);
            })));
        rows.push(steam_persisted_timezone_row(pref,clock.writable));
    } else {
        rows.push(steam_clock_unknown_row(t!("24-hour clock")));
        rows.push(steam_clock_unknown_row(t!("Launcher clock time zone")));
    }
    // Managed Aurora extras retain their stable IDs and actions, but never
    // displace the official controls ahead of the time-zone field.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    rows.push(Row::SystemGroupHeading { group: SystemGroup::Maintenance });
    rows.extend(updates.maintenance);
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    rows.push(Row::SystemGroupHeading { group: SystemGroup::Device });
    rows.push(info(t!("Aurora version"), env!("CARGO_PKG_VERSION")));
    // Keep boot readback in Device information, never as primary update status.
    // A complete or conflicting device label keeps its independent provenance.
    rows.extend(steam_system_identity_rows(hw, updates.installed_os_version.as_deref(), i18n::language())
        .into_iter()
        .map(|(label, value)| Row::Info { label: label.into(), value }));
    rows
}

fn touchscreen_diagnostic_value_for(
    lang: i18n::Lang,
    readback: super::super::system::TouchscreenReadback,
) -> String {
    use super::super::system::{
        TouchscreenAbsentSource as Absent, TouchscreenReadback as Readback,
        TouchscreenSource as Source, TouchscreenUnavailableReason as Reason,
    };
    let detected = t!("Detected", @lang lang);
    let not_detected = t!("Not detected", @lang lang);
    let unavailable = t!("Unavailable", @lang lang);
    let text = |en, fr, es, ru, zh| steam_system_text_for(lang, en, fr, es, ru, zh);
    match readback {
        Readback::Pending => text("Checking…", "Vérification…", "Comprobando…", "Проверка…", "正在检查…").to_owned(),
        Readback::Detected(Source::SysfsInput) => format!(
            "{detected} ({})",
            text("sysfs input", "entrée sysfs", "entrada sysfs", "ввод sysfs", "sysfs 输入")
        ),
        Readback::Detected(Source::RuntimeTouch) => format!(
            "{detected} ({})",
            text("touch input observed", "tactile observé", "táctil observado", "зафиксировано касание", "已观察到触控输入")
        ),
        Readback::Detected(Source::EnvOverride) => format!(
            "{detected} ({})",
            text("override", "forcé", "forzado", "переопределение", "环境变量覆盖")
        ),
        Readback::Detected(Source::SteamDeckProfile) => format!(
            "{detected} ({})",
            text("Steam Deck profile", "profil Steam Deck", "perfil de Steam Deck", "профиль Steam Deck", "Steam Deck 预设")
        ),
        Readback::ConfirmedAbsent(Absent::SysfsInput) => format!(
            "{not_detected} ({})",
            text("sysfs input", "entrée sysfs", "entrada sysfs", "ввод sysfs", "sysfs 输入")
        ),
        Readback::ConfirmedAbsent(Absent::EnvOverride) => format!(
            "{not_detected} ({})",
            text("override", "forcé", "forzado", "переопределение", "环境变量覆盖")
        ),
        Readback::Unavailable(Reason::PermissionDenied) => format!(
            "{unavailable} ({})",
            text("permission denied", "autorisation refusée", "permiso denegado", "доступ запрещён", "权限被拒绝")
        ),
        Readback::Unavailable(Reason::EmptyInventory) => format!(
            "{unavailable} ({})",
            text("empty device inventory", "aucun périphérique d'entrée", "sin dispositivos de entrada", "список устройств пуст", "输入设备列表为空")
        ),
        Readback::Unavailable(Reason::UnreadableCapabilities) => format!(
            "{unavailable} ({})",
            text("unreadable capabilities", "capacités illisibles", "capacidades ilegibles", "нечитаемые возможности", "无法读取输入能力")
        ),
        Readback::Unavailable(Reason::NoProvider) => format!(
            "{unavailable} ({})",
            text("no probe available", "aucune sonde disponible", "sin sonda disponible", "нет источника проверки", "无可用探针")
        ),
        Readback::Unavailable(Reason::ProbeDisabled) => format!(
            "{unavailable} ({})",
            text("probe disabled", "sonde désactivée", "sonda desactivada", "опрос отключён", "硬件探针已禁用")
        ),
    }
}

fn display_diagnostic_value_for(
    lang: i18n::Lang,
    screen: egui::Vec2,
    scale: f32,
    density: &super::super::system::CurrentOutputDensityReadback,
) -> String {
    use super::super::system::{
        CurrentOutputDensityReadback as Density, OutputDensityUnavailableReason as Reason,
    };
    let unavailable = t!("Unavailable", @lang lang);
    let text = |en, fr, es, ru, zh| steam_system_text_for(lang, en, fr, es, ru, zh);
    let mut display = format!("{:.0}×{:.0} · {:.0}%", screen.x, screen.y, scale * 100.0);
    match density {
        Density::Verified(v) if v.is_valid() => {
            display.push_str(&format!(" · {:.0} PPI ({})", v.ppi, v.output.connector));
        }
        Density::Verified(_) => {
            display.push_str(&format!(" · PPI {unavailable}"));
        }
        Density::Unavailable(Reason::MissingProvider) => {
            display.push_str(&format!(
                " · PPI {unavailable} ({})",
                text(
                    "no current output provider",
                    "aucun fournisseur de sortie actif",
                    "sin proveedor de salida activa",
                    "нет источника текущего вывода",
                    "无当前输出提供器",
                )
            ));
        }
        Density::Unavailable(Reason::Pending) => {
            display.push_str(&format!(
                " · PPI {}",
                text("checking…", "vérification…", "comprobando…", "проверка…", "检查中…")
            ));
        }
        Density::Unavailable(Reason::AmbiguousTopology) => {
            display.push_str(&format!(
                " · PPI {unavailable} ({})",
                text(
                    "ambiguous output",
                    "sortie ambiguë",
                    "salida ambigua",
                    "неоднозначный вывод",
                    "输出未唯一确定",
                )
            ));
        }
        Density::Unavailable(Reason::IdentityOrViewportMismatch) => {
            display.push_str(&format!(
                " · PPI {unavailable} ({})",
                text(
                    "output changed",
                    "sortie modifiée",
                    "salida modificada",
                    "вывод изменился",
                    "输出身份或旋转已变化",
                )
            ));
        }
        Density::Unavailable(Reason::NoVerifiedEdid) => {
            display.push_str(&format!(
                " · PPI {unavailable} ({})",
                text(
                    "no verified EDID",
                    "EDID non vérifié",
                    "sin EDID verificado",
                    "нет подтверждённого EDID",
                    "无已验证 EDID",
                )
            ));
        }
    }
    display
}

fn classic_npu_row(hw: Option<&HardwareProbeSnapshot>, wake: u64, locale: hardware_info::DisplayLocale) -> Row {
    // An absent or previous-wake receipt is not an observation of an inactive NPU.
    let value = hw.and_then(|hw| hw.system_snapshot_at(wake)).map_or_else(
        || t!("Unknown").to_owned(),
        |current| {
            debug_assert!(current.npu.is_read_only() && !current.npu.writable());
            current.npu.format_summary(locale)
        },
    );
    Row::Info { label: t!("NPU power status (read-only)").into(), value }
}

fn classic_system_identity_rows(
    hw: Option<&HardwareProbeSnapshot>, locale: hardware_info::DisplayLocale, lang: i18n::Lang,
) -> impl Iterator<Item = Row> {
    let labels = system_identity_labels(lang);
    let unknown = t!("Unknown", @lang lang);
    let rows = hw.map_or_else(
        || labels.map(|label| (label, unknown.to_owned())).to_vec(),
        |hw| hw.system.format_rows(locale),
    );
    rows.into_iter()
        .filter(move |(label, value)| labels.contains(label) || (value.as_str() != "Unknown" && value.as_str() != "\u{672a}\u{77e5}"))
        .map(|(label, value)| Row::Info { label: label.into(), value })
}

pub(super) fn system_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, steam_skin: bool, _gap2_system: bool) -> Vec<Row> {
    let screen = ctx.content_rect().size();
    let (wake, now) = poll_hardware_probe(&mut bp.settings, f, ctx);
    if steam_skin && !bp.in_game() {
        let mut clock = sampled_steam_clock(steam_clock_settings_access(bp, ctx));
        clock.writable &= !f.app.demo;
        let mut rows = steam_system_controls_readback(clock,
            bp.settings.hw_probe.as_ref().and_then(|(_, h)| h.system_snapshot_at(wake)),
            update_channels::rows(ctx, bp.page_focus_epoch));
        rows.extend(current_device_sample_rows(ctx, now, wake));
        return rows;
    }
    poll_clock_diag(bp, f, ctx);

    let mode = bp.system_mode_label(f.app.demo);
    let lang = i18n::language();
    let display = display_diagnostic_value_for(lang, screen, f.s, &bp.sys_status.current_output_density);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let [version, source, updates] = crate::updater::details().map(|(label, value)| Row::Info { label, value });
    let mut out = vec![
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        version,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        source,
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Row::Info { label: t!("Aurora version").into(), value: env!("CARGO_PKG_VERSION").into() },
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Row::Info { label: "steam://".into(), value: t!("Aurora does not change the system default for steam:// links.").into() },
        Row::Info { label: t!("Mode").into(), value: mode.into() },
        Row::Info { label: t!("Session").into(), value: bp.sys_status.session_label.clone() },
        Row::Info {
            label: t!("Display").into(),
            value: display,
        },
        Row::Info {
            label: t!("Touchscreen").into(),
            value: touchscreen_diagnostic_value_for(lang, bp.system.touchscreen_readback()),
        },
        Row::Info { label: t!("Controllers connected").into(), value: bp.pads.to_string() },
    ];
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let manual = crate::updater::manual_check().map(|(label, value)| Row::Info {
            label: label.into(), value: value.into(),
        });
        // First capture the unchanged legacy [build version, source]
        // prefix plus batteries/network; insert policy after it.
        out.insert(0, Row::Info { label: t!("Wi-Fi").into(), value: bp.sys_status.wifi_detail().into() });
        out.insert(0, Row::Info { label: t!("Battery").into(), value: super::super::system::power::frame_battery_snapshot(ctx, &bp.sys_status).detail });
        let rehearsal = update_rehearsal_rows(ctx, crate::updater::update_rehearsal_enabled(), bp.in_game(), f.app.demo,
            crate::updater::run_isolated_update_recovery_rehearsal);
        out = update_summary_with_rehearsal(out, 4, updates, manual, steam_skin && !bp.in_game(), _gap2_system, rehearsal);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(pct) = bp.sys_status.battery_percent {
        let label = if bp.sys_status.battery_charging {
            format!("{pct}% ({})", t!("Charging"))
        } else {
            format!("{pct}%")
        };
        out.push(Row::Info { label: t!("Battery").into(), value: label });
    }
    // Stage 2: Cold-Boot Clock Sync status & live async NTP + plain-HTTP Date diagnostics.
    let clock_status_val = format_clock_diag_status(bp);
    out.push(Row::Info {
        label: t!("Cold-Boot Clock Sync").into(),
        value: clock_status_val,
    });
    out.push(Row::Button {
        key: "sys-clock-sync-check".into(),
        icon: icons::REFRESH,
        label: t!("Run Clock Sync Diagnostics").into(),
        danger: false,
        checked: false,
        act: act(move |bp, f, ctx| {
            schedule_clock_diag(bp, f, ctx, true);
        }),
    });
    // Stage 2: Strictly read-only System Diagnostics / Battery / NPU telemetry (hardware_info.rs).
    // Redline: Odin3 NPU Power 0.1.1 is strictly read-only; never writes to /run/vela-npu/power/.
    let locale = hardware_info::DisplayLocale::current();
    if let Some((_, hw)) = &bp.settings.hw_probe {
        out.push(Row::Info {
            label: t!("System diagnostics (read-only)").into(),
            value: hw.system.update_channel.label(locale).into(),
        });
        out.extend(classic_system_identity_rows(hw.system_snapshot_at(wake), locale, lang));
        if let Some(sample) = hw.battery
            && (sample.value.health_percent().is_some()
                || sample.value.watts().is_some()
                || sample.value.cycle_count.is_some()
                || sample.value.temperature_celsius().is_some())
        {
            out.push(Row::Info {
                label: t!("Battery health").into(),
                value: hw.battery_health_at(wake, now).map_or_else(
                    || t!("Unknown").into(),
                    |(_, battery)| battery.format_summary(locale),
                ),
            });
        }
    } else {
        out.push(Row::Info {
            label: t!("System diagnostics (read-only)").into(),
            value: t!("Loading…").into(),
        });
        out.extend(classic_system_identity_rows(None, locale, lang));
    }
    out.push(classic_npu_row(bp.settings.hw_probe.as_ref().map(|(_, hw)| hw), wake, locale));
    if steam_skin {
        out.insert(0, interface_language_row(true));
    }
    out
}


const SAFE_VOLUME_STEPS_PCT: [u8; 11] = [50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150];
const AUDIO_OUT_SLIDER: &str = "audio-master-volume";
const AUDIO_IN_SLIDER: &str = "audio-mic-gain";
const AUDIO_PREF_UNDO: &str = "w13-audio-pref-undo";

pub(super) fn audio_reset_caption(undo: bool) -> &'static str {
    if undo {
        steam_system_text("Undo audio reset", "Annuler la réinitialisation audio", "Deshacer el reinicio de audio",
            "Отменить сброс звука", "撤销音频重置")
    } else {
        steam_system_text("Reset audio settings", "Réinitialiser les paramètres audio", "Restablecer configuración de audio",
            "Сбросить настройки звука", "重置音频设置")
    }
}

pub(super) fn audio_output_heading() -> &'static str {
    steam_system_text("Output", "Sortie", "Salida", "Вывод", "输出")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AudioSliderView {
    pub(super) target: Option<SettingsAudioTarget>,
    pub(super) percent: Option<u8>,
    /// Mute belongs to this exact observed endpoint, not to the painted gain.
    pub(super) mute: Option<bool>,
    pub(super) maximum: u8,
    pub(super) enabled: bool,
}

pub(super) fn audio_slider_view(ctx: &egui::Context, key: &str) -> Option<AudioSliderView> {
    ctx.data(|data| data.get_temp(Id::new(("w13-audio-slider", key))))
}

fn settings_audio_generation_matches(ticket: Option<AudioTicket>, published: Option<u64>, current: Option<u64>) -> bool {
    current.is_some() && published == current && ticket.is_some_and(|t| t.output_generation == current)
}

fn settings_master_volume_available(
    managed_available: bool,
    managed_volume: Option<u8>,
    output: Option<&SettingsAudioNode>,
) -> bool {
    managed_available && managed_volume.is_some()
        && output.is_some_and(|node| node.target.kind == SettingsAudioKind::Output
            && node.is_default && node.target.serial > 0 && node.volume.is_some() && node.mute.is_some())
}

// The observed physical node and its adjustable mixer level are independent
// facts. Keep the existing operation gates; explain why a visible device is
// read-only without claiming that it disappeared.
#[derive(Clone, Copy)]
struct SettingsMixerReadback {
    can_adjust: bool,
    target_known: bool,
    level_known: bool,
    mute_known: bool,
}

impl SettingsMixerReadback {
    const GRAPH_ONLY: Self = Self {
        can_adjust: true, target_known: true, level_known: true, mute_known: true,
    };

    fn managed_ready(self) -> bool {
        self.can_adjust && self.target_known && self.level_known && self.mute_known
    }

    fn reason_while_pending(self, node: Option<&SettingsAudioNode>, pending: bool) -> &'static str {
        let reason = self.unavailable_reason(node);
        if pending && !reason.is_empty() { t!("Checking audio devices…") } else { reason }
    }

    fn unavailable_reason(self, node: Option<&SettingsAudioNode>) -> &'static str {
        let Some(node) = node else { return t!("No verified audio device"); };
        if node.target.serial == 0 || !self.target_known {
            steam_system_text("Audio device identity unavailable", "Identité du périphérique audio indisponible",
                "Identidad del dispositivo de audio no disponible", "Идентификатор аудиоустройства недоступен",
                "无法核实音频设备标识")
        } else if node.volume.is_none() || !self.level_known {
            t!("Audio level unavailable")
        } else if node.mute.is_none() || !self.mute_known {
            t!("Mute status unavailable")
        } else if !self.can_adjust {
            settings_audio_controls_unavailable()
        } else { "" }
    }
}

fn settings_audio_controls_unavailable() -> &'static str {
    steam_system_text("Audio controls unavailable", "Commandes audio indisponibles",
        "Controles de audio no disponibles", "Управление звуком недоступно", "音频控制不可用")
}

fn settings_managed_audio_busy(bp: &BigPicture) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let state = &bp.sys_status.controls;
        state.pending_mixer || state.pending_audio || state.switching
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = bp;
        false
    }
}

fn verified_settings_bt_card<'a>(snapshot: &'a SettingsAudioSnapshot, name: &str) -> Option<&'a SettingsAudioNode> {
    let mut matches = snapshot.nodes.iter().filter(|node|
        node.target.kind == SettingsAudioKind::Card && node.target.name == name);
    let first = matches.next()?;
    (first.target.serial > 0 && matches.next().is_none()).then_some(first)
}

// Preserve the native BlueZ description when it is unknown; localize only
// established catalog labels. Both the selected value and choice menu use this.
fn audio_profile_label(key: &str) -> String {
    match key {
        "High Fidelity (A2DP)" => t!("High Fidelity (A2DP)").into(),
        "Handsfree (HFP/HSP)" => t!("Handsfree (HFP/HSP)").into(),
        "Off" => t!("Off").into(),
        "Default" => t!("Default").into(),
        other => i18n::tr_dyn(other),
    }
}

fn audio_gain_row(
    key: &'static str, title: &str, node: Option<&SettingsAudioNode>, max: u8,
    ready: bool, why: &str, ctx: &egui::Context, ticket: Option<AudioTicket>,
) -> Row {
    let pct = node.and_then(|r| r.volume);
    let target = node.map(|r| r.target.clone());
    let mute = node.and_then(|r| r.mute);
    let enabled = ready && target.as_ref().is_some_and(|id| id.serial > 0) && pct.is_some() && mute.is_some();
    if matches!(key, AUDIO_OUT_SLIDER | AUDIO_IN_SLIDER) {
        let visual = AudioSliderView { target: target.clone(), percent: pct,
            mute: target.as_ref().filter(|id| id.serial > 0).and(mute), maximum: max, enabled };
        ctx.data_mut(|data| data.insert_temp(Id::new(("w13-audio-slider", key)), visual));
    }
    let value = match (pct, mute) {
        (Some(p), Some(true)) => format!("{p}% · {}", t!("Muted")),
        (Some(p), _) => format!("{p}%"),
        _ => t!("Unknown").to_owned(),
    };
    let note = if enabled { "" } else if !why.is_empty() { why } else {
        let reason = SettingsMixerReadback::GRAPH_ONLY.unavailable_reason(node);
        if reason.is_empty() { settings_audio_controls_unavailable() } else { reason }
    };
    choice(key, title, note, value, !enabled || pct == Some(0), !enabled || pct.is_some_and(|p| p >= max),
        StepAct { menu: None, run: Box::new(move |bp, f, ctx, change| {
            let (Some(target), Some(was), Some(muted)) = (target, pct, mute) else { return; };
            if !enabled { return; }
            let ceiling = match target.kind {
                SettingsAudioKind::Output => bp.settings.audio_prefs.sanitized().max_safe_volume_pct.min(100),
                SettingsAudioKind::Stream => bp.settings.audio_prefs.sanitized().max_safe_volume_pct,
                SettingsAudioKind::Input => audio_mixer::MAX_VOLUME_PCT,
                SettingsAudioKind::Card => return,
            };
            if max != ceiling { return; }
            let to = match change {
                ChoiceChange::Step(delta) if delta < 0 && was > max => max,
                ChoiceChange::Step(delta) => (i32::from(was) + 5 * delta.signum()).clamp(0, i32::from(max)) as u8,
                ChoiceChange::Pick(index) if index <= usize::from(max) => index as u8,
                ChoiceChange::Pick(_) => return,
            };
            if was != to { submit_settings_audio(bp, f, ctx, ticket, SettingsAudioRequest {
                target, edit: SettingsAudioEdit::Gain { was, to, muted },
            }); }
        }) },
    )
}

fn policy_option<'a>(configured: Option<Option<&str>>, names: impl Iterator<Item = &'a str>) -> Option<usize> {
    match configured {
        Some(None) => Some(0),
        Some(Some(name)) => names.enumerate().find_map(|(i, n)| (n == name).then_some(i+1)),
        None => None,
    }
}

#[test]
fn w40_one_endpoint_default_pin_and_unknown_have_distinct_selection() {
    let names = || ["endpoint"].into_iter();
    assert_eq!(policy_option(Some(None), names()), Some(0));
    assert_eq!(policy_option(Some(Some("endpoint")), names()), Some(1));
    assert_eq!(policy_option(Some(Some("unplugged")), names()), None);
    assert_eq!(policy_option(None, names()), None);
}

// Compact text is only a presentation of observed descriptions. Keep the
// official common-family caption for one Built-in Audio endpoint; if several
// share it, use the observed distinct suffix only when no *different* label
// would become identical. Exact duplicates get a separate opaque-key ordinal
// below. Never guess a device type, capability, port, or route identity.
fn default_audio_card_label<'a>(
    physical: &'a str, snapshot: Option<&SettingsAudioSnapshot>, kind: SettingsAudioKind,
) -> &'a str {
    const BUILT_IN: &str = "Built-in Audio";
    let same_caption = |label: &str| label == BUILT_IN || label.starts_with("Built-in Audio ");
    let Some(snapshot) = snapshot else { return physical; };
    if !same_caption(physical) { return physical; }
    let family = snapshot.nodes.iter().filter(|node|
        node.target.kind == kind && same_caption(&node.label)).count();
    if family == 1 { return BUILT_IN; }
    let Some(suffix) = physical.strip_prefix("Built-in Audio ").filter(|s| !s.trim().is_empty()) else {
        return physical;
    };
    let collides = snapshot.nodes.iter().any(|node| node.target.kind == kind
        && node.label != physical && (node.label.trim().eq_ignore_ascii_case(suffix)
            || node.label.strip_prefix("Built-in Audio ")
                .is_some_and(|other| other.trim().eq_ignore_ascii_case(suffix))));
    if collides { physical } else { suffix }
}

/// A deterministic visual ordinal distinguishes identical descriptions
/// without printing the private backend name, index, serial, or menu key.
/// It changes only with the actual same-direction roster; dispatch still
/// uses the exact reviewed target and authoritative policy, never the ordinal.
fn audio_duplicate_ordinal(snapshot: Option<&SettingsAudioSnapshot>, target: &SettingsAudioTarget,
    physical: &str) -> Option<usize>
{
    let snapshot = snapshot?;
    let mut keys: Vec<_> = snapshot.nodes.iter()
        .filter(|node| node.target.kind == target.kind
            && node.label.trim().eq_ignore_ascii_case(physical.trim()))
        .map(|node| node.target.menu_key()).collect();
    keys.sort();
    keys.dedup();
    if keys.len() < 2 { return None; }
    keys.iter().position(|key| key == &target.menu_key()).map(|index| index+1)
}

fn audio_route_display(label: &str, ordinal: Option<usize>) -> String {
    ordinal.map_or_else(|| label.to_owned(), |n| format!("{n} · {label}"))
}

// Compare the complete caption the existing guarded picker paints, including its
// independent denial explanation. Use the same normalized comparisons for
// both base captions and rendered captions; never expose an endpoint key.
fn audio_output_visible_caption(label: &str, denial: Option<&Option<String>>) -> String {
    match denial {
        Some(Some(reason)) if !reason.is_empty() => format!("{label} · {reason}"),
        Some(_) => label.to_owned(),
        None => format!("{label} · {}", t!("Unavailable")),
    }
}

fn audio_caption_key(label: &str) -> String {
    label.trim().to_lowercase()
}

/// The caller has already chosen the real, same-direction roster and
/// calculated its admission. Keep ordinary labels unchanged. For a conflict,
/// produce a unique ordinal before the full original caption (even when a
/// device description itself starts with an ordinal). Reserve all original
/// captions before minting new ones so they cannot steal a later row's name.
fn disambiguate_output_captions(
    entries: &mut [(String, String)], denied: &[Option<String>], reserved: &[&str],
) {
    use std::collections::BTreeSet;
    let forms = |i: usize, label: &str| {
        [audio_caption_key(label),
            audio_caption_key(&audio_output_visible_caption(label, denied.get(i)))]
    };
    let mut used: BTreeSet<String> = reserved.iter().map(|label| audio_caption_key(label)).collect();
    let originals: BTreeSet<String> = entries.iter().enumerate()
        .flat_map(|(i, (_, label))| forms(i, label)).collect();
    // Order the tie break by opaque identity, not enumeration or selection.
    // This order is only for choosing labels; the actual rows never move.
    let mut order: Vec<_> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| entries[a].0.cmp(&entries[b].0));
    for i in order {
        let original = entries[i].1.clone();
        if forms(i, &original).iter().any(|form| used.contains(form)) {
            for ordinal in 1.. {
                let candidate = audio_route_display(&original, Some(ordinal));
                if forms(i, &candidate).iter().all(|form|
                    !used.contains(form) && !originals.contains(form))
                {
                    entries[i].1 = candidate;
                    break;
                }
            }
        }
        used.extend(forms(i, &entries[i].1));
    }
}


fn native_audio_route_admits(request: &SettingsAudioRequest, snap: &SettingsAudioSnapshot) -> bool {
    #[cfg(any(target_os = "linux", test))]
    {
        if matches!(&request.edit, SettingsAudioEdit::FollowDefault { .. }) {
            request.clear_default_if_fresh(snap).is_some()
        } else {
            request.command_if_fresh(snap).is_some()
        }
    }
    #[cfg(not(any(target_os = "linux", test)))]
    { let _ = (request, snap); false }
}

fn native_audio_device_denial(
    request: &SettingsAudioRequest, snap: &SettingsAudioSnapshot, selected: bool,
) -> Option<String> {
    if selected {
        // The checked mark already describes an unchanged setting. Explain only the
        // important exception: the saved pin is not the currently observed route.
        let mismatch = matches!(&request.edit, SettingsAudioEdit::Pin { .. })
            && snap.current(request.target.kind).is_none_or(|n| n.target != request.target);
        return Some(if mismatch { steam_system_text("Saved; another device is active",
            "Enregistré ; un autre périphérique est actif", "Guardado; otro dispositivo está activo",
            "Сохранено; активно другое устройство", "已保存；当前使用其他设备") } else { "" }.into());
    }
    if native_audio_route_admits(request, snap) { return None; }
    let node = snap.nodes.iter().find(|node| node.target == request.target);
    let reason = match (&request.edit, request.target.kind) {
        (SettingsAudioEdit::FollowDefault { .. }, _) =>
            steam_system_text("Cannot safely restore the default", "Rétablissement du réglage par défaut non vérifié",
                "No se puede restablecer el valor predeterminado con seguridad", "Безопасный сброс не подтверждён", "无法安全恢复默认设备"),
        (SettingsAudioEdit::Pin { ceiling, .. }, SettingsAudioKind::Output)
            if node.and_then(|n| n.volume).is_some_and(|v| v > *ceiling) =>
            steam_system_text("Above the volume limit", "Volume supérieur à la limite", "Supera el límite de volumen",
                "Превышен предел громкости", "音量超过安全上限"),
        (_, SettingsAudioKind::Input) if node.and_then(|n| n.mute).is_none() => t!("Mute status unavailable"),
        (_, SettingsAudioKind::Input) if node.and_then(|n| n.mute) == Some(false)
            && snap.current(SettingsAudioKind::Input).and_then(|n| n.mute) != Some(false) =>
            t!("The selected input is not muted."),
        _ => steam_system_text("Device routing is unverified", "Routage du périphérique non vérifié",
            "Ruta del dispositivo sin verificar", "Маршрут устройства не подтверждён", "设备路由未核实"),
    };
    Some(reason.into())
}

fn audio_device_row(
    key: &'static str, label: &str, kind: SettingsAudioKind,
    snapshot: Option<&SettingsAudioSnapshot>, ready: bool, why: &str, mixer_reason: &str,
    ticket: Option<AudioTicket>, ceiling: u8,
) -> Row {
    let policy = snapshot.and_then(|s| s.policy.clone());
    let direction = SettingsRoutePolicy::index(kind);
    let current = snapshot.and_then(|s| s.current(kind));
    let current_target = current.map(|row| row.target.clone());
    let current_mute = current.and_then(|row| row.mute);
    let choices = snapshot.into_iter().flat_map(|snap| snap.nodes.iter())
        .filter(|r| r.target.kind == kind && r.target.serial > 0 && !r.target.name.is_empty()
            && policy.as_ref().is_some_and(|p| p.includes(&r.target)))
        .map(|r| (r.target.clone(), r.label.clone(), r.mute)).collect::<Vec<_>>();
    let configured = policy.as_ref().zip(direction).map(|(p,i)| p.configured[i].as_deref());
    let selected = policy_option(configured, choices.iter().map(|(t,_,_)| t.name.as_str()));
    let physical = current.map(|r| r.label.as_str()).filter(|s| !s.is_empty()).unwrap_or(t!("Unavailable"));
    let current_ordinal = current.and_then(|node| audio_duplicate_ordinal(snapshot, &node.target, physical));
    let legacy_physical = audio_route_display(physical, current_ordinal);
    let reset_unavailable = steam_system_text("Reset to Default is unavailable.", "Le retour au périphérique par défaut est indisponible.",
        "No se puede restablecer el dispositivo predeterminado.", "Сброс на устройство по умолчанию недоступен.", "无法恢复跟随默认设备。");
    let pinned_mismatch = matches!(configured, Some(Some(name))
        if !current_target.as_ref().is_some_and(|target| target.name == name));

    let current_in_policy = current_target.as_ref().is_some_and(|target|
        policy.as_ref().is_some_and(|p| p.includes(target)));
    let can_route = ready && !choices.is_empty()
        && (kind == SettingsAudioKind::Output
            || current_in_policy && snapshot.and_then(|s| s.captures_idle) == Some(true));
    let mut requests = Vec::new();
    let mut denied = Vec::new();
    if can_route {
        if let (Some(snap), Some(policy)) = (snapshot, policy.as_ref()) {
            requests.push(current_target.as_ref().filter(|_| current_in_policy).map(|target| SettingsAudioRequest {
                target: target.clone(), edit: SettingsAudioEdit::FollowDefault {
                    policy: policy.clone(), ceiling, input_mute: current_mute,
                },
            }));
            requests.extend(choices.iter().map(|(target, _, observed_mute)| Some(audio_device_pick_request(
                kind, current_target.clone(), policy, target.clone(), ceiling, *observed_mute))));
            denied.extend(requests.iter().enumerate().map(|(index, request)| match request {
                Some(request) => native_audio_device_denial(request, snap, selected == Some(index)),
                None => Some(reset_unavailable.to_owned()),
            }));
        }
    }
    let can_follow = matches!(denied.first(), Some(None));
    let mut physical_menu: Vec<_> = choices.iter().map(|(id, label, _)| (id.menu_key(),
        audio_route_display(if label.is_empty() { t!("Unknown") } else { label.as_str() },
            audio_duplicate_ordinal(snapshot, id, label)))).collect();
    let current_key = current_target.as_ref().map(|target| target.menu_key());
    let output_labels = can_route && kind == SettingsAudioKind::Output;
    let physical_label = |entries: &[(String, String)]| current_key.as_ref().and_then(|key|
        entries.iter().find(|(id, _)| id == key).map(|(_, title)| title.clone()))
        .unwrap_or_else(|| legacy_physical.clone());
    let caption = default_audio_card_label(physical, snapshot, kind);
    let compact = |full: &str| {
        if full != legacy_physical { full.to_owned() }
        else { audio_route_display(caption, current_ordinal) }
    };
    if output_labels {
        disambiguate_output_captions(&mut physical_menu, &denied[1..], &[t!("Cancel")]);
    }
    // The automatic strategy retains its established localized caption. The
    // current physical description was resolved first so its ordinal names
    // the same route here. A physical alias of the policy must yield.
    let first_physical = if output_labels { physical_label(&physical_menu) } else { legacy_physical.clone() };
    let automatic = format!("{} ({first_physical})", t!("Default"));
    let follow_label = if matches!(configured, Some(Some(_))) && !can_follow {
        format!("{automatic} · {}", t!("Unavailable"))
    } else { automatic.clone() };
    if output_labels {
        let actual_follow = audio_output_visible_caption(&follow_label, denied.first());
        let compact_default = format!("{} ({})", t!("Default"), compact(&first_physical));
        disambiguate_output_captions(&mut physical_menu, &denied[1..], &[
            t!("Cancel"), &automatic, &follow_label, &actual_follow, &compact_default,
        ]);
    }
    let full_physical = if output_labels { physical_label(&physical_menu) } else { legacy_physical.clone() };
    let full_value = match configured {
        Some(None) => automatic.clone(),
        Some(Some(name)) => {
            let pin = choices.iter().enumerate().find(|(_, (target, _, _))| target.name == name)
                .map(|(i, (target, label, _))| {
                    if output_labels { physical_menu[i].1.clone() } else {
                        audio_route_display(label, audio_duplicate_ordinal(snapshot, target, label))
                    }
                }).unwrap_or_else(|| t!("Unavailable").into());
            if !pinned_mismatch { pin } else {
                let active = steam_system_text("Current", "Actuel", "Actual", "Сейчас", "当前");
                format!("{pin} ({active}: {full_physical})")
            }
        }
        _ => full_physical.clone(),
    };
    let current_caption = compact(&full_physical);
    let value = if matches!(configured, Some(None)) {
        format!("{} ({current_caption})", t!("Default"))
    } else if matches!(configured, Some(Some(_))) && !pinned_mismatch && caption != "Built-in Audio" {
        current_caption.clone()
    } else {
        full_value.clone()
    };
    let menu = can_route.then(|| std::iter::once(("route:default".to_owned(), follow_label))
        .chain(physical_menu).collect::<Vec<_>>()).unwrap_or_default();

    let note = if !why.is_empty() { why } else if kind == SettingsAudioKind::Input
        && snapshot.is_some_and(|s| s.captures_idle != Some(true)) { t!("Input selection is unavailable while capture is active or unverified.") }
        else if !can_route && current.is_none() { t!("No verified audio device") }
        else if policy.is_none() { steam_system_text("Routing policy is unavailable.", "La politique de routage est indisponible.",
            "La política de enrutamiento no está disponible.", "Режим маршрутизации недоступен.", "无法核实音频路由策略。") }
        else if !can_route {
            if !current_in_policy || choices.is_empty() {
                steam_system_text("Current device routing is unverified.", "Le routage du périphérique actuel n’est pas vérifié.",
                    "El enrutamiento del dispositivo actual no está verificado.", "Маршрутизация текущего устройства не подтверждена.",
                    "无法核实当前设备的路由。")
            } else if !mixer_reason.is_empty() { mixer_reason } else { settings_audio_controls_unavailable() }
        } else if matches!(configured, Some(Some(_))) && !can_follow { reset_unavailable } else { "" };
    // A healthy selector already has the full native description in its
    // expanded menu. Do not repeat it below the public title. Disabled or
    // unverified routes, a pinned/current mismatch, and unknown policy
    // selection still need the actual description/reason in the passive row.
    let detail = if (!can_route || pinned_mismatch || selected.is_none())
        && (value != full_value || physical.chars().count() > 20
            || matches!(configured, Some(Some(_))) && full_value.chars().count() > 30)
    {
        Some(if matches!(configured, Some(Some(_))) { full_value.as_str() } else { full_physical.as_str() })
    } else { None };
    let note = match detail {
        Some(full) if !note.is_empty() => format!("{note}\n{full}"),
        Some(full) => full.to_owned(),
        None => note.to_owned(),
    };
    // Each paint supplies a fresh ticket and the exact current request. The
    // renderer checks this frame's admission before closing, and the writer
    // rechecks on its independent live snapshot before dispatch.
    let mut admitted = requests.into_iter().enumerate().map(|(i, req)|
        if matches!(denied.get(i), Some(None)) { req } else { None }).collect::<Vec<_>>();
    let mut step = keyed_menu_step(menu, selected, move |bp, f, ctx, change| {
        let ChoiceChange::Pick(index) = change else { return; };
        if let Some(request) = admitted.get_mut(index).and_then(Option::take) {
            submit_settings_audio(bp, f, ctx, ticket, request);
        }
    });
    if let Some(menu) = step.menu.as_mut() { menu.denied = Some(denied); }
    choice(key, label, &note, value, true, true, step)
}

fn audio_device_pick_request(
    kind: SettingsAudioKind,
    current_target: Option<SettingsAudioTarget>,
    policy: &SettingsRoutePolicy,
    target: SettingsAudioTarget,
    ceiling: u8,
    observed_mute: Option<bool>,
) -> SettingsAudioRequest {
    let current_in_policy = current_target.as_ref().is_some_and(|t| policy.includes(t));
    let edit = if kind == SettingsAudioKind::Output && !current_in_policy {
        // Hotplug recovery when default output is absent or fell onto a virtual
        // node outside policy: Route issues the exact same set-default-sink
        // command and supports previous: None / non-policy previous.
        SettingsAudioEdit::Route { previous: current_target }
    } else {
        SettingsAudioEdit::Pin {
            previous: current_target,
            policy: policy.clone(),
            ceiling,
            input_mute: observed_mute,
        }
    };
    SettingsAudioRequest { target, edit }
}

fn audio_fallback_output_target(
    snap: &SettingsAudioSnapshot,
) -> Option<(Option<SettingsAudioTarget>, SettingsAudioTarget, Option<bool>)> {
    let previous = snap.current(SettingsAudioKind::Output).map(|node| node.target.clone());
    let candidate = |require_policy: bool| {
        snap.nodes.iter().find(|node| {
            node.target.kind == SettingsAudioKind::Output
                && node.target.serial > 0
                && !node.target.name.is_empty()
                && previous.as_ref().is_none_or(|prev| node.target != *prev)
                && (!require_policy || snap.policy.as_ref().is_some_and(|p| p.includes(&node.target)))
        })
    };
    let fallback = candidate(true).or_else(|| candidate(false))?;
    Some((previous, fallback.target.clone(), fallback.mute))
}

#[cfg(test)]
pub(super) use w50_audio_node_and_mixer_readback::{locked_route_fixture, rail_fixture};

#[cfg(test)]
mod w50_audio_node_and_mixer_readback {
    use super::*;

    fn graph() -> SettingsAudioSnapshot { graph_with_second_input(false) }

    fn graph_with_second_input(duplicate: bool) -> SettingsAudioSnapshot {
        use serde_json::json;
        let server = audio_mixer::SettingsAudioServer { cookie: 1, socket_device: 2, socket_inode: 3 };
        let node = |kind, index, serial, name: &str, label: &str, volume| SettingsAudioNode {
            target: SettingsAudioTarget { server, kind, index, serial, name: name.into() },
            label: label.into(), volume: Some(volume), mute: Some(false), is_default: true,
            active_profile: None, profiles: Vec::new(),
        };
        let mut snapshot = SettingsAudioSnapshot {
            server,
            nodes: vec![
                node(SettingsAudioKind::Output, 10, 11, "fixture-out", "Fixture output", 45),
                node(SettingsAudioKind::Input, 20, 21, "fixture-in", "Fixture input", 73),
            ],
            captures_idle: Some(true), policy: None,
        };
        // Real policy parser, no backend requests or forged capability.
        let mut raw = json!([
            {"type":"PipeWire:Interface:Core","id":0,"info":{"cookie":501}},
            {"type":"PipeWire:Interface:Client","id":8,"info":{"props":{"object.serial":30,"application.process.binary":"wireplumber"}}},
            {"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default","object.serial":31,"client.id":"8"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"fixture-in"}},
                    {"subject":0,"key":"default.audio.sink","value":{"name":"fixture-out"}}]},
            {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"fixture-in","object.serial":21,"media.class":"Audio/Source"}}},
            {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"fixture-out","object.serial":11,"media.class":"Audio/Sink"}}}
        ]);
        if duplicate {
            let mut other = snapshot.nodes[1].clone();
            other.target.name = "fixture-in-b".into();
            other.target.index = 30;
            other.target.serial = 31;
            other.is_default = false;
            snapshot.nodes.push(other);
            raw.as_array_mut().unwrap().push(json!({"id":30,"type":"PipeWire:Interface:Node",
                "info":{"props":{"node.name":"fixture-in-b","object.serial":31,"media.class":"Audio/Source"}}}));
        }
        let raw = raw.to_string();
        snapshot.policy = audio_mixer::settings_route_policy(raw.as_bytes(),
            "Settings\n └─ Default Configured Devices:", (2,3), &snapshot);
        assert!(snapshot.policy.is_some());
        snapshot
    }

    fn output_caption_graph(labels: &[String], generation: u64) -> SettingsAudioSnapshot {
        use serde_json::json;
        let mut snap = graph();
        snap.nodes[0].label = labels[0].clone();
        let template = snap.nodes[0].clone();
        for (i, label) in labels.iter().enumerate().skip(1) {
            let mut node = template.clone();
            node.target.index += i as u32 + 50;
            node.target.serial += i as u64 + 100 + generation;
            node.target.name = format!("fixture-sink-{i}-{generation}");
            node.label = label.clone();
            node.is_default = false;
            snap.nodes.push(node);
        }
        let mut raw = json!([
            {"type":"PipeWire:Interface:Core","id":0,"info":{"cookie":501}},
            {"type":"PipeWire:Interface:Client","id":8,"info":{"props":{"object.serial":30,"application.process.binary":"wireplumber"}}},
            {"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default","object.serial":31,"client.id":"8"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"fixture-in"}},
                    {"subject":0,"key":"default.audio.sink","value":{"name":"fixture-out"}}]}
        ]);
        for node in &snap.nodes {
            let class = if node.target.kind == SettingsAudioKind::Output {"Audio/Sink"} else {"Audio/Source"};
            raw.as_array_mut().unwrap().push(json!({"id":node.target.index,
                "type":"PipeWire:Interface:Node","info":{"props":{
                    "node.name":node.target.name,"object.serial":node.target.serial,"media.class":class
                }}}));
        }
        snap.policy = audio_mixer::settings_route_policy(raw.to_string().as_bytes(),
            "Settings\n └─ Default Configured Devices:", (2,3), &snap);
        assert!(snap.policy.is_some());
        snap
    }

    #[test]
    fn w53_output_caption_collisions_reserve_automatic_and_guarded_final_labels() {
        use std::collections::{BTreeMap, BTreeSet};
        use SettingsAudioKind::Output;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let device = if lang == i18n::Lang::English { "USB DAC" } else { "USB 解码器" };
                let ordinary = "A long external endpoint with a different ordinary description".to_owned();
                let alias = format!("{} ({device})", t!("Default"));
                let labels = vec![device.into(), alias.clone(), ordinary.clone()];
                let mut snap = output_caption_graph(&labels, 0);
                let row = |g: &SettingsAudioSnapshot| audio_device_row("audio-output-device","Output",
                    Output, Some(g), true,"","",None,80);
                let project = |g: &SettingsAudioSnapshot| {
                    let Row::Choice {value,step,..} = row(g) else {panic!("output choice")};
                    let menu = step.menu.unwrap();
                    let guards = menu.denied.as_ref().unwrap();
                    let mut base = BTreeSet::new();
                    let mut visible = BTreeSet::new();
                    for (i,(key,caption)) in menu.entries.iter().enumerate() {
                        assert!(base.insert(audio_caption_key(caption)), "duplicate public label: {caption}");
                        let shown = audio_output_visible_caption(caption,guards.get(i));
                        assert!(visible.insert(audio_caption_key(&shown)), "duplicate visible label: {shown}");
                        assert!(!caption.contains("fixture-sink"));
                        assert!(!caption.contains(key.as_str()));
                    }
                    (value, menu)
                };
                let (value, menu) = project(&snap);
                assert_eq!(value, alias);
                assert_eq!(menu.entries[0], ("route:default".to_owned(), alias.clone()));
                assert_eq!(menu.selected, Some(0));
                let alias_target = snap.nodes[2].target.clone();
                let alias_index = menu.entries.iter().position(|(key,_)| key == &alias_target.menu_key()).unwrap();
                assert_ne!(menu.entries[alias_index].1, alias);
                assert!(menu.entries.iter().any(|(_,caption)| caption == &ordinary));
                snap.policy.as_mut().unwrap().configured[SettingsRoutePolicy::index(Output).unwrap()] = Some(alias_target.name.clone());
                let (pin_value, pinned) = project(&snap);
                let pinned_caption = &pinned.entries[pinned.selected.unwrap()].1;
                assert_eq!(pinned.entries[pinned.selected.unwrap()].0, alias_target.menu_key());
                assert!(pin_value.starts_with(pinned_caption.as_str()) && pinned_caption != &alias);
                // The original reported collision plus a same-name literal
                // and guard-generated alias. Exercise the actual policy and
                // production row, not an independent copy of the allocator.
                let guarded = "Guarded physical".to_owned();
                let labels = vec![device.into(), device.into(),format!("1 · {device}"),
                    ordinary.clone(),guarded.clone(),"temporary".into(),
                    format!("{} (1 · {device})", t!("Default")),
                    format!("{} (2 · {device})", t!("Default"))];
                let mut snap = output_caption_graph(&labels, 0);
                snap.nodes[5].volume = Some(81);
                let (_, initial) = project(&snap);
                let guarded_key = snap.nodes[5].target.menu_key();
                let guard_index = initial.entries.iter().position(|(key,_)| key == &guarded_key).unwrap();
                let reason = initial.denied.as_ref().unwrap()[guard_index].as_ref().unwrap();
                assert!(!reason.is_empty());
                snap.nodes[6].label = format!("{guarded} · {reason}");
                let (_, menu) = project(&snap);
                let captions = menu.entries.iter().cloned().collect::<BTreeMap<_,_>>();
                assert!(captions.values().any(|label| label == &ordinary));
                snap.nodes.swap(2,3);
                let (_, reordered) = project(&snap);
                assert_eq!(captions, reordered.entries.iter().cloned().collect::<BTreeMap<_,_>>(), "opaque-key tie-break must not depend on roster order");
            });
        }
    }

    #[test]
    fn w53_output_collision_picker_replacement_and_back_stay_keyed_at_scale() {
        use crate::bigpicture::Press;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || for (width,scale,pct) in [(416.0,1.0,100_u8),(720.0,1.42,150),(880.0,1.5,150)] {
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.open_settings_at(AUDIO,0.0);
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                let owner = Id::unique(("bp-set-row",AUDIO,"audio-output-device"));
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids = vec![owner];
                let screen = Rect::from_min_size(egui::Pos2::ZERO,vec2(width,720.0));
                let device = if lang == i18n::Lang::English {
                    "External output with a deliberately long measured name"
                } else {"具有非常长的实际说明文字的外置音频输出设备"};
                let labels = vec![device.into(), device.into(), format!("1 · {device}")];
                let first = output_caption_graph(&labels,0);
                let replacement = output_caption_graph(&labels,500);
                let mut drive = |bp: &mut BigPicture, g: &SettingsAudioSnapshot, open,
                    press: Option<Press>, aim: bool| {
                    let mut pressed: Vec<_> = press.map(|p|(p,false)).into_iter().collect();
                    let mut picked = None;
                    let mut raw = egui::RawInput {screen_rect:Some(screen),focused:true,..Default::default()};
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
                    let mut out = ctx.run_ui(raw, |ui| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,pct);
                        let input = capture_settings_dropdown(bp,&ctx,&mut pressed,true,true);
                        let Row::Choice {value,step,..} = audio_device_row("audio-output-device","Output",
                            SettingsAudioKind::Output,Some(g),true,"","",None,100) else {unreachable!()};
                        route_listed_setting_row(bp,&ctx,owner,"Output",&value,true,open,step);
                        if aim && let Some((origin, opened)) = &bp.settings.listed_dropdown.opened {
                            bp.settings.listed_dropdown.focus.current = Some(origin.row.with(("listed-options",AUDIO,*opened)).with(2_usize));
                        }
                        if let Some((section,row,choice)) = bp.settings.listed_dropdown.draw(ui,screen,scale,&input,None) {
                            restore_listed_choice(bp,section,row);
                            picked = choice.map(|(step,i)| step.menu.unwrap().entries[i].0.clone());
                        }
                    });
                    textures.finish(&mut out);
                    picked
                };
                drive(&mut bp,&first,true,None,false);
                drive(&mut bp,&first,false,None,true);
                assert!(drive(&mut bp,&replacement,false,Some(Press::A),true).is_none(),
                    "same visible text must not give an old action to a replacement key");
                assert!(!bp.settings.listed_dropdown.is_open());
                drive(&mut bp,&replacement,true,None,false);
                drive(&mut bp,&replacement,false,None,true);
                assert!(drive(&mut bp,&replacement,false,Some(Press::B),true).is_none());
                assert_eq!(bp.settings.last_focus,Some(owner));
                drive(&mut bp,&replacement,true,None,false);
                drive(&mut bp,&replacement,false,None,true);
                assert_eq!(drive(&mut bp,&replacement,false,Some(Press::A),true),
                    Some(replacement.nodes[2].target.menu_key()));
            });
        }
    }


    #[test]
    fn settings_audio_picker_marks_guarded_input_and_unsafe_output_unavailable() {
        use SettingsAudioKind::{Input,Output};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese, i18n::Lang::French,
            i18n::Lang::Russian, i18n::Lang::Spanish] {
            crate::builtin::with_language(lang, || {
                let mut graph = graph_with_second_input(true);
                let long_label = steam_system_text("External desk microphone with a deliberately long description",
                    "Microphone externe de bureau avec une description très longue",
                    "Micrófono externo de escritorio con una descripción larga",
                    "Внешний настольный микрофон с очень длинным описанием", "带有很长说明的外置桌面麦克风");
                graph.nodes[2].label = long_label.into();
                let input = graph.nodes[2].target.menu_key();
                let menu = |g: &SettingsAudioSnapshot, kind, ceiling| {
                    let Row::Choice { step, .. } = audio_device_row("fixture","Fixture",kind,
                        Some(g),true,"","",None,ceiling) else { panic!("native choice missing") };
                    step.menu.expect("actual menu")
                };
                graph.nodes[1].mute = Some(true);
                for (mute, allowed) in [(Some(false),false),(None,false),(Some(true),true)] {
                    graph.nodes[2].mute = mute;
                    let pick = menu(&graph,Input,100);
                    let i = pick.entries.iter().position(|(key,_)|key == &input).unwrap();
                    assert_eq!(pick.entries[i].1,long_label);
                    assert_eq!(pick.denied.as_ref().unwrap()[i].is_none(),allowed);
                    assert_eq!(pick.selected,Some(0));
                }
                graph.policy.as_mut().unwrap().configured[1] = Some(graph.nodes[2].target.name.clone());
                let saved = menu(&graph,Input,100);
                assert_eq!(saved.entries[saved.selected.unwrap()].0,input);
                assert!(saved.denied.as_ref().unwrap()[saved.selected.unwrap()].is_some(),
                    "an already saved pin is not a request to reapply it to a different current route");
                let speaker = graph.nodes[0].target.menu_key();
                for (gain, allowed) in [(Some(81),false),(None,false),(Some(80),true)] {
                    graph.nodes[0].volume = gain;
                    let pick = menu(&graph,Output,80);
                    let i = pick.entries.iter().position(|(key,_)|key == &speaker).unwrap();
                    assert_eq!(pick.denied.as_ref().unwrap()[i].is_none(),allowed);
                    assert!(pick.denied.as_ref().unwrap()[0].is_some());
                }
            });
        }
    }

    #[test]
    fn settings_audio_picker_hotplug_updates_admission_and_back_restores_live_owner() {
        use crate::bigpicture::Press;
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese,i18n::Lang::French,
            i18n::Lang::Russian,i18n::Lang::Spanish] {
            crate::builtin::with_language(lang, || for pct in [100_u8,150] {
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.open_settings_at(AUDIO,0.0);
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                let owner = Id::unique(("bp-set-row",AUDIO,"audio-input-source"));
                let survivor = Id::unique(("bp-set-row",AUDIO,"audio-output-device"));
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids = vec![owner,survivor];
                let screen = Rect::from_min_size(egui::Pos2::ZERO,vec2(416.0,650.0));
                let mut graph = graph_with_second_input(true);
                graph.nodes[1].mute = Some(true);
                graph.nodes[2].label = format!("{} · {} · {}", t!("Input device"), t!("Input device"), t!("Input device"));
                let mut drive = |bp: &mut BigPicture, g: Option<&SettingsAudioSnapshot>, open,
                    key: Option<Press>, aim: bool| {
                    let mut pressed: Vec<_> = key.map(|p|(p,false)).into_iter().collect();
                    let mut picked = None;
                    let mut raw = egui::RawInput {screen_rect:Some(screen),focused:true,..Default::default()};
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
                    let mut out = ctx.run_ui(raw, |ui| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,pct);
                        let input = capture_settings_dropdown(bp,&ctx,&mut pressed,true,true);
                        let Row::Choice { value,step,.. } = audio_device_row("audio-input-source","Input",
                            SettingsAudioKind::Input,g,g.is_some(),"","",None,100) else {unreachable!()};
                        route_listed_setting_row(bp,&ctx,owner,"Input",&value,true,open,step);
                        if aim && let Some((origin, opened)) = &bp.settings.listed_dropdown.opened {
                            bp.settings.listed_dropdown.focus.current = Some(origin.row.with(("listed-options",AUDIO,*opened)).with(2_usize));
                        }
                        if let Some((section,row,choice)) = bp.settings.listed_dropdown.draw(ui,screen,1.0,&input,None) {
                            restore_listed_choice(bp,section,row);
                            picked = choice.map(|(step,i)| step.menu.unwrap().entries[i].0.clone());
                        }
                    });
                    textures.finish(&mut out);
                    picked
                };
                drive(&mut bp,Some(&graph),true,None,false);
                drive(&mut bp,Some(&graph),false,None,true);
                assert!(drive(&mut bp,Some(&graph),false,Some(Press::A),true).is_none());
                assert!(bp.settings.listed_dropdown.is_open(), "rejected A stays in the picker");
                graph.nodes[2].mute = Some(true);
                assert!(drive(&mut bp,Some(&graph),false,Some(Press::A),true).is_none(),
                    "the release on the change frame must not select");
                drive(&mut bp,Some(&graph),false,None,true);
                assert_eq!(drive(&mut bp,Some(&graph),false,Some(Press::A),true),Some(graph.nodes[2].target.menu_key()));
                drive(&mut bp,Some(&graph),true,None,false);
                drive(&mut bp,Some(&graph),false,Some(Press::B),false);
                assert_eq!(bp.settings.last_focus,Some(owner));
                drive(&mut bp,Some(&graph),true,None,false);
                bp.settings.root_row_ids = vec![survivor];
                assert!(drive(&mut bp,None,false,None,false).is_none());
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.settings.last_focus,Some(survivor));
            });
        }
    }

    #[test]
    fn w52_game_qam_audio_choices_exact_direction_capture_and_disconnect() {
        let mut snap=graph();
        let now=Instant::now();
        let ticket=AudioTicket{visit:7,request:9,started_at:now,output_generation:Some(2)};
        let output=game_audio_choices(&snap,SettingsAudioKind::Output,ticket,100,true,"Output").unwrap();
        let input=game_audio_choices(&snap,SettingsAudioKind::Input,ticket,100,true,"Input").unwrap();
        for (choices,kind) in [(&output,SettingsAudioKind::Output),(&input,SettingsAudioKind::Input)] {
            assert_eq!(choices.len(),2);
            assert!(choices[0].selected&&!choices[0].enabled);
            assert!(choices[1].current&&choices[1].enabled);
            assert!(choices.iter().all(|c|c.request.target.kind==kind&&c.stamp()==(7,9)));
            assert_ne!(choices[1].key,choices[1].request.target.name);
            assert!(matches!(&choices[1].request.edit,SettingsAudioEdit::Pin{..}));
        }
        for capture in [None,Some(false)] {
            snap.captures_idle=capture;
            let choices=game_audio_choices(&snap,SettingsAudioKind::Input,ticket,100,true,"Input").unwrap();
            assert!(choices.iter().all(|c|!c.enabled));
            assert!(game_audio_choices(&snap,SettingsAudioKind::Output,ticket,100,true,"Output").unwrap()[1].enabled);
        }
        snap.captures_idle=Some(true);
        let read_only=game_audio_choices(&snap,SettingsAudioKind::Input,ticket,100,false,"Input").unwrap();
        assert!(read_only.iter().all(|c|!c.enabled));
        let newer=game_audio_choices(&snap,SettingsAudioKind::Input,AudioTicket{request:10,..ticket},100,true,"Input").unwrap();
        assert!(!input[1].same_choice(&newer[1]));
        snap.nodes.retain(|node|node.target.kind!=SettingsAudioKind::Input);
        assert!(game_audio_choices(&snap,SettingsAudioKind::Input,ticket,100,true,"Input").is_none());
        assert!(game_audio_choices(&snap,SettingsAudioKind::Output,ticket,100,true,"Output").is_some());
    }


    #[test]
    fn w52_game_input_duplicate_public_labels_keep_actual_readback_not_saved_pin() {
        let mut snap = graph_with_second_input(true);
        // The default actually in use is the first input, not the saved pin.
        snap.policy.as_mut().unwrap().configured[1] = Some("fixture-in-b".into());
        let ticket = AudioTicket { visit:1, request:2, started_at:Instant::now(), output_generation:Some(3) };
        let rows = game_audio_choices(&snap, SettingsAudioKind::Input, ticket,100,true,"Microphone").unwrap();
        let current = rows.iter().find(|r|r.current).unwrap();
        let pinned = rows.iter().find(|r|r.selected).unwrap();
        assert_ne!(current.label, pinned.label);
        assert!(!current.selected && !pinned.current);
        assert_eq!(rows[0].label, format!("{} ({})",t!("Default"),current.label));
        assert!(rows.iter().all(|r| !r.label.contains("fixture-in")));
    }

    fn selector(snap: &SettingsAudioSnapshot, kind: SettingsAudioKind, ready: bool, why: &str,
        mixer: SettingsMixerReadback) -> (String, String, bool) {
        let row = audio_device_row("fixture-audio-device", "Fixture device", kind, Some(snap),
            ready, why, mixer.unavailable_reason(snap.current(kind)), None, 100);
        let Row::Choice { note, value, step, .. } = row else { panic!("expected selector") };
        (note, value, step.menu.is_some())
    }

    #[test]
    fn present_input_with_missing_managed_level_is_read_only_not_absent_and_output_stays_adjustable() {
        let snap = graph();
        let missing = SettingsMixerReadback { level_known: false, ..SettingsMixerReadback::GRAPH_ONLY };
        assert!(!missing.managed_ready());
        let (note, selected, menu) = selector(&snap, SettingsAudioKind::Input, missing.managed_ready(), "", missing);
        assert_eq!(note, t!("Audio level unavailable"));
        assert!(selected.contains("Fixture input"));
        assert!(!menu);
        let (note, selected, menu) = selector(&snap, SettingsAudioKind::Output, true, "", SettingsMixerReadback::GRAPH_ONLY);
        assert!(note.is_empty() && selected.contains("Fixture output") && menu);
        let full = SettingsMixerReadback::GRAPH_ONLY;
        assert!(full.managed_ready());
        let (note, selected, menu) = selector(&snap, SettingsAudioKind::Input, full.managed_ready(), "", full);
        assert!(note.is_empty() && selected.contains("Fixture input") && menu);
    }

    #[test]
    fn w50_default_audio_caption_keeps_full_labels_and_opaque_menu_values() {
        let mut snap = graph();
        snap.nodes[0].label = "Built-in Audio Speakers".into();
        snap.nodes[1].label = "Built-in Audio Internal Microphone".into();
        for kind in [SettingsAudioKind::Output, SettingsAudioKind::Input] {
            let target = snap.current(kind).unwrap();
            let row = audio_device_row("fixture-audio-device", "Fixture", kind, Some(&snap),
                true, "", "", None, 100);
            let Row::Choice { value, note, step, .. } = row else { panic!("expected selector") };
            assert_eq!(value, format!("{} (Built-in Audio)", t!("Default")));
            assert!(note.is_empty(), "the enabled dropdown already owns the full description");
            let menu = step.menu.unwrap();
            assert_eq!(menu.selected, Some(0));
            assert_eq!(menu.entries[0], ("route:default".to_owned(),
                format!("{} ({})", t!("Default"), target.label)));
            assert!(menu.entries.iter().any(|(key, label)|
                key == &target.target.menu_key() && label == &target.label));
        }
        // A pinned default device keeps its concrete description instead
        // of masquerading as the policy's automatic option.
        let input_index = SettingsRoutePolicy::index(SettingsAudioKind::Input).unwrap();
        snap.policy.as_mut().unwrap().configured[input_index] = Some("fixture-in".into());
        let (_, pinned, _) = selector(&snap, SettingsAudioKind::Input, true, "", SettingsMixerReadback::GRAPH_ONLY);
        assert_eq!(pinned, snap.nodes[1].label);
        snap.policy.as_mut().unwrap().configured[input_index] = None;

        // Two actual source descriptions sharing a family keep distinct
        // observed suffixes; neither can collapse the selected route key.
        let mut second = snap.nodes[1].clone();
        second.target.serial += 1;
        second.target.name = "different-source".into();
        second.label = "Built-in Audio Rear Microphone".into();
        second.is_default = false;
        snap.nodes.push(second);
        let target = snap.current(SettingsAudioKind::Input).unwrap();
        assert_eq!(default_audio_card_label(&target.label, Some(&snap), SettingsAudioKind::Input),
            "Internal Microphone");
        let (note, value, _) = selector(&snap, SettingsAudioKind::Input, true, "", SettingsMixerReadback::GRAPH_ONLY);
        assert_eq!(value, format!("{} (Internal Microphone)", t!("Default")));
        assert!(note.is_empty());
        // A different actual device already called the candidate suffix
        // prohibits that short form. Exact duplicates get a stable ordinal.
        let mut third = snap.nodes[2].clone();
        third.target.serial += 10;
        third.target.name = "fixture-other-source".into();
        third.label = "Internal Microphone".into();
        snap.nodes.push(third);
        assert_eq!(default_audio_card_label("Built-in Audio Internal Microphone", Some(&snap),
            SettingsAudioKind::Input), "Built-in Audio Internal Microphone");
        snap.nodes.pop();
        snap.nodes[2].label = snap.nodes[1].label.clone();
        let first = snap.nodes[1].target.clone();
        let second = snap.nodes[2].target.clone();
        let a = audio_duplicate_ordinal(Some(&snap), &first, &snap.nodes[1].label).unwrap();
        let b = audio_duplicate_ordinal(Some(&snap), &second, &snap.nodes[2].label).unwrap();
        assert_ne!(a,b);
        assert_ne!(first.menu_key(),second.menu_key());
        snap.nodes.swap(1,2);
        assert_eq!(audio_duplicate_ordinal(Some(&snap), &first, "Built-in Audio Internal Microphone"),Some(a));
        assert_eq!(audio_duplicate_ordinal(Some(&snap), &second, "Built-in Audio Internal Microphone"),Some(b));
        snap.nodes.retain(|node| node.target != second);
        assert_eq!(audio_duplicate_ordinal(Some(&snap), &first, "Built-in Audio Internal Microphone"),None);
    }

    #[test]
    fn w50_long_disabled_device_keeps_identity_reason_and_full_description() {
        let mut snap = graph();
        snap.nodes[1].label = "An external USB microphone with a distinct long native name".into();
        let unavailable = SettingsMixerReadback { target_known: false, ..SettingsMixerReadback::GRAPH_ONLY };
        let (note, value, menu) = selector(&snap, SettingsAudioKind::Input, false, "", unavailable);
        assert!(!menu);
        assert!(value.contains(snap.nodes[1].label.as_str()));
        assert_eq!(note, format!("{}\n{}", unavailable.unavailable_reason(snap.current(SettingsAudioKind::Input)),
            snap.nodes[1].label));
        snap.nodes[1].label = "Built-in Audio Internal Microphone".into();
        let (note, value, menu) = selector(&snap, SettingsAudioKind::Input, false, "", unavailable);
        assert_eq!(value, format!("{} (Built-in Audio)", t!("Default")));
        assert!(note.starts_with(unavailable.unavailable_reason(snap.current(SettingsAudioKind::Input))));
        assert!(note.ends_with(snap.nodes[1].label.as_str()) && !menu);
    }

    pub(in crate::bigpicture::settings) fn locked_route_fixture(mic: bool, label: &str,
        why: &str, ready: bool) -> Row {
        let mut snap = graph();
        snap.nodes[usize::from(mic)].label = label.into();
        let (key, title, kind) = if mic { ("audio-input-source", "Input device", SettingsAudioKind::Input) }
            else { ("audio-output-device", "Output device", SettingsAudioKind::Output) };
        audio_device_row(key, title, kind, Some(&snap), ready, why, "", None, 100)
    }

    pub(in crate::bigpicture::settings) fn rail_fixture(ctx: &egui::Context, microphone: bool,
        percent: Option<u8>, mute: Option<bool>, ready: bool) -> Row
    {
        let mut snap = graph();
        let node = &mut snap.nodes[usize::from(microphone)];
        node.volume = percent;
        node.mute = mute;
        let (key, title) = if microphone { (AUDIO_IN_SLIDER, "Microphone") } else { (AUDIO_OUT_SLIDER, "Volume") };
        audio_gain_row(key, title, Some(node), 100, ready, "", ctx, None)
    }

    #[test]
    fn native_gain_projection_follows_the_observed_endpoint_after_unplug() {
        let mut snap = graph();
        let ctx = egui::Context::default();
        let primary = snap.nodes[0].clone();
        let mut fallback = primary.clone();
        fallback.target.serial += 30;
        fallback.target.index += 30;
        fallback.target.name = "fallback-speaker".into();
        fallback.mute = Some(true);
        fallback.is_default = false;
        snap.nodes.push(fallback);
        let (previous, next, muted) = audio_fallback_output_target(&snap).unwrap();
        assert_eq!(previous.as_ref(), Some(&primary.target));
        assert_eq!(muted, Some(true));
        let project = |node: &SettingsAudioNode, ready| {
            let _ = audio_gain_row(AUDIO_OUT_SLIDER, "Volume", Some(node), 100, ready, "", &ctx, None);
            audio_slider_view(&ctx, AUDIO_OUT_SLIDER).unwrap()
        };
        let before = project(&primary, true);
        let next = snap.nodes.iter_mut().find(|n| n.target == next).unwrap();
        next.is_default = true;
        let after = project(next, true);
        assert_eq!(before.percent, after.percent);
        assert_ne!(before.target, after.target);
        assert_eq!((before.mute, after.mute), (Some(false), Some(true)));
        assert!(after.enabled, "adjusting gain and unmuting are separate");
        let locked = project(next, false);
        assert!(!locked.enabled && locked.mute == Some(true));
        next.volume = None;
        assert_eq!(project(next, false).mute, Some(true));
        next.target.serial = 0;
        assert_eq!(project(next, false).mute, None, "no identity, no mute witness");
    }

    #[test]
    fn missing_level_never_invents_a_slider_fraction_and_known_readback_remains_read_only() {
        let mut snap = graph();
        let ctx = egui::Context::default();
        let missing = SettingsMixerReadback { level_known: false, ..SettingsMixerReadback::GRAPH_ONLY };
        let input = snap.current(SettingsAudioKind::Input);
        let row = audio_gain_row(AUDIO_IN_SLIDER, "Fixture gain", input, audio_mixer::MAX_VOLUME_PCT,
            false, missing.unavailable_reason(input), &ctx, None);
        let Row::Choice { note, value, at_start, at_end, .. } = row else { panic!("expected slider") };
        assert_eq!(note, t!("Audio level unavailable"));
        assert_eq!(value, "73%");
        assert!(at_start && at_end);
        let visual = audio_slider_view(&ctx, AUDIO_IN_SLIDER).unwrap();
        assert_eq!(visual.percent, Some(73));
        assert!(!visual.enabled);

        snap.nodes[1].volume = None;
        let input = snap.current(SettingsAudioKind::Input);
        let row = audio_gain_row(AUDIO_IN_SLIDER, "Fixture gain", input, audio_mixer::MAX_VOLUME_PCT,
            false, missing.unavailable_reason(input), &ctx, None);
        let Row::Choice { value, .. } = row else { panic!("expected slider") };
        assert_eq!(value, t!("Unknown"));
        let visual = audio_slider_view(&ctx, AUDIO_IN_SLIDER).unwrap();
        assert_eq!(visual.percent, None);
        assert!(!visual.enabled && visual.target.is_some());
    }

    #[test]
    fn route_reason_keeps_busy_capture_policy_identity_and_absence_distinct() {
        let mut snap = graph();
        let good = SettingsMixerReadback::GRAPH_ONLY;
        let unavailable = SettingsMixerReadback { can_adjust: false, ..good };
        let (note, value, menu) = selector(&snap, SettingsAudioKind::Input, false, "", unavailable);
        assert_eq!(note, settings_audio_controls_unavailable());
        assert!(value.contains("Fixture input") && !menu);
        let (note, _, menu) = selector(&snap, SettingsAudioKind::Input, false,
            t!("Applying audio change…"), unavailable);
        assert_eq!(note, t!("Applying audio change…"));
        assert!(!menu);
        for capture in [None, Some(false)] {
            snap.captures_idle = capture;
            let (note, value, menu) = selector(&snap, SettingsAudioKind::Input, true, "", good);
            assert_eq!(note, t!("Input selection is unavailable while capture is active or unverified."));
            assert!(value.contains("Fixture input") && !menu);
        }
        snap.captures_idle = Some(true);
        let policy = snap.policy.take();
        let (note, value, menu) = selector(&snap, SettingsAudioKind::Input, true, "", good);
        assert!(!note.is_empty() && note != t!("No verified audio device"));
        assert!(value.contains("Fixture input") && !menu);
        snap.policy = policy;
        snap.nodes[1].target.serial = 22;
        let (note, value, menu) = selector(&snap, SettingsAudioKind::Input, true, "", good);
        assert!(!note.is_empty() && note != t!("No verified audio device"));
        assert!(value.contains("Fixture input") && !menu);
        snap.nodes.remove(1);
        let (note, value, menu) = selector(&snap, SettingsAudioKind::Input, false, "", good);
        assert_eq!(note, t!("No verified audio device"));
        assert!(!value.contains("Fixture input") && !menu);
    }

    #[test]
    fn m29u_output_selector_and_fallback_stay_reachable_when_default_missing_virtual_or_volume_missing() {
        let good = SettingsMixerReadback::GRAPH_ONLY;

        // Case 1: External output unplugged -> current(Output) == None,
        // while a live policy output ("fixture-out") remains available.
        let mut missing_default = graph();
        missing_default.nodes[0].is_default = false;
        assert!(missing_default.current(SettingsAudioKind::Output).is_none());
        assert!(!settings_master_volume_available(
            true,
            missing_default.current(SettingsAudioKind::Output).and_then(|n| n.volume),
            missing_default.current(SettingsAudioKind::Output),
        ));
        let row = audio_device_row(
            "audio-output-device", "Output device", SettingsAudioKind::Output,
            Some(&missing_default), true, "", "", None, 100,
        );
        let Row::Choice { step, .. } = row else { panic!("expected selector") };
        let menu = step.menu.expect("selector must open when live policy output exists");
        assert!(menu.entries.iter().any(|(k, _)| k == &missing_default.nodes[0].target.menu_key()));
        let (prev, fallback, mute) = audio_fallback_output_target(&missing_default)
            .expect("fallback output must stay reachable when current default is missing");
        assert!(prev.is_none());
        assert_eq!(fallback, missing_default.nodes[0].target);
        let req = audio_device_pick_request(
            SettingsAudioKind::Output, prev, missing_default.policy.as_ref().unwrap(),
            fallback.clone(), 100, mute,
        );
        assert!(matches!(req.edit, SettingsAudioEdit::Route { previous: None }));
        assert_eq!(
            req.command_if_fresh(&missing_default),
            Some(vec!["set-default-sink".to_owned(), "fixture-out".to_owned()])
        );
        let mut fence = audio_mixer::SettingsDeviceReceiptFence::default();
        assert!(fence.observe(&req, &missing_default, &missing_default, true));
        let mut after = missing_default.clone();
        after.nodes[0].is_default = true;
        assert!(fence.observe(&req, &missing_default, &after, true));
        assert!(req.confirmed(&after));

        // Busy or empty choices must still gate the selector.
        let (_, _, busy_menu) = selector(&missing_default, SettingsAudioKind::Output, false,
            t!("Applying audio change…"), good);
        assert!(!busy_menu);
        let mut no_outputs = missing_default.clone();
        no_outputs.nodes.retain(|n| n.target.kind != SettingsAudioKind::Output);
        let (note, _, empty_menu) = selector(&no_outputs, SettingsAudioKind::Output, true, "", good);
        assert!(!empty_menu);
        assert_eq!(note, t!("No verified audio device"));

        // Case 2: Default fell onto a virtual node outside policy, while a live
        // policy output ("fixture-out") remains available.
        let mut virtual_default = missing_default.clone();
        let mut dummy = virtual_default.nodes[0].clone();
        dummy.target.index = 99;
        dummy.target.serial = 999;
        dummy.target.name = "auto_null".into();
        dummy.label = "Dummy Output".into();
        dummy.is_default = true;
        virtual_default.nodes.push(dummy.clone());
        virtual_default.policy.as_mut().unwrap().configured[0] = Some("fixture-out".into());
        let row = audio_device_row(
            "audio-output-device", "Output device", SettingsAudioKind::Output,
            Some(&virtual_default), true, "", "", None, 100,
        );
        let Row::Choice { step, .. } = row else { panic!("expected selector") };
        let menu = step.menu.expect("selector must open when default is a virtual node outside policy");
        assert!(menu.entries[0].1.contains(t!("Unavailable")), "FollowDefault must remain gated");
        assert!(menu.entries.iter().any(|(k, _)| k == &virtual_default.nodes[0].target.menu_key()));
        let (prev, fallback, mute) = audio_fallback_output_target(&virtual_default)
            .expect("fallback output must pick live policy sink over virtual node");
        assert_eq!(prev, Some(dummy.target.clone()));
        assert_eq!(fallback, virtual_default.nodes[0].target);
        let req = audio_device_pick_request(
            SettingsAudioKind::Output, prev, virtual_default.policy.as_ref().unwrap(),
            fallback, 100, mute,
        );
        assert_eq!(
            req.command_if_fresh(&virtual_default),
            Some(vec!["set-default-sink".to_owned(), "fixture-out".to_owned()])
        );

        // Case 3: Current output is in policy but volume == None (so master
        // volume output_ready is false), while another live policy output exists.
        let mut missing_volume = graph();
        missing_volume.nodes[0].volume = None;
        assert!(!settings_master_volume_available(
            true,
            missing_volume.current(SettingsAudioKind::Output).and_then(|n| n.volume),
            missing_volume.current(SettingsAudioKind::Output),
        ));
        let mut speakers = missing_volume.nodes[0].clone();
        speakers.target.index = 12;
        speakers.target.serial = 13;
        speakers.target.name = "built-in-speakers".into();
        speakers.label = "Built-in Speakers".into();
        speakers.volume = Some(40);
        speakers.is_default = false;
        missing_volume.nodes.push(speakers.clone());
        let raw = serde_json::json!([
            {"type":"PipeWire:Interface:Core","id":0,"info":{"cookie":501}},
            {"type":"PipeWire:Interface:Client","id":8,"info":{"props":{"object.serial":30,"application.process.binary":"wireplumber"}}},
            {"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default","object.serial":31,"client.id":"8"},
                "metadata":[{"subject":0,"key":"default.audio.source","value":{"name":"fixture-in"}},
                    {"subject":0,"key":"default.audio.sink","value":{"name":"fixture-out"}}]},
            {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"fixture-in","object.serial":21,"media.class":"Audio/Source"}}},
            {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"fixture-out","object.serial":11,"media.class":"Audio/Sink"}}},
            {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"built-in-speakers","object.serial":13,"media.class":"Audio/Sink"}}}
        ]).to_string();
        missing_volume.policy = audio_mixer::settings_route_policy(
            raw.as_bytes(), "Settings\n └─ Default Configured Devices:", (2, 3), &missing_volume,
        );
        let row = audio_device_row(
            "audio-output-device", "Output device", SettingsAudioKind::Output,
            Some(&missing_volume), true, "", t!("Audio level unavailable"), None, 100,
        );
        let Row::Choice { step, .. } = row else { panic!("expected selector") };
        let menu = step.menu.expect("selector must open when volume is missing but live policy outputs exist");
        assert!(menu.entries.iter().any(|(k, _)| k == &speakers.target.menu_key()));
        let req = audio_device_pick_request(
            SettingsAudioKind::Output,
            missing_volume.current(SettingsAudioKind::Output).map(|n| n.target.clone()),
            missing_volume.policy.as_ref().unwrap(),
            speakers.target.clone(), 100, speakers.mute,
        );
        assert!(matches!(req.edit, SettingsAudioEdit::Pin { .. }));
        assert_eq!(
            req.command_if_fresh(&missing_volume),
            Some(vec!["set-default-sink".to_owned(), "built-in-speakers".to_owned()])
        );
    }
}

fn audio_mute_row(snapshot: &SettingsAudioSnapshot, node: &SettingsAudioNode,
    microphone: bool, ready: bool, ticket: Option<AudioTicket>) -> Row {
    let target = &node.target;
    let title = if microphone { t!("Microphone mute").to_owned() }
        else { format!("{} · {}", t!("Mute"), node.label) };
    // The stream parser clears the route name and readbacks for a reused index.
    // A default mic may still have a colliding non-default sibling: its observed
    // bit must not become either an Off/On mark or an actionable toggle.
    let bound = target.server == snapshot.server && target.serial > 0 && !target.name.is_empty()
        && (!microphone || snapshot.nodes.iter().filter(|n| n.target.kind == target.kind
            && (n.target.index == target.index || n.target.serial == target.serial)).count() == 1);
    let Some(was) = node.mute.filter(|_| bound) else {
        return Row::Info { label: title, value: t!("Mute status unavailable").to_owned() };
    };
    let target = target.clone();
    let key = if microphone { "audio-mic-mute".to_owned() } else { format!("audio-stream-mute-{}", target.menu_key()) };
    let enabled = ready && (!microphone || !was);
    let note = if microphone { t!("Muting the microphone does not start capture.") } else { "" };
    toggle_enabled(key, &title, note, was, enabled, act(move |bp, f, ctx| {
        if enabled {
            submit_settings_audio(bp, f, ctx, ticket, SettingsAudioRequest {
                target, edit: SettingsAudioEdit::Mute { was, to: !was },
            });
        }
    }))
}

#[test]
fn m44t_unverified_mute_is_not_an_off_switch() {
    use serde_json::json;
    let server = SettingsAudioServer { cookie: 1, socket_device: 2, socket_inode: 3 };
    for (kind, mic) in [(SettingsAudioKind::Input, true), (SettingsAudioKind::Stream, false)] {
        let entry = |serial: u64, mute: Option<bool>| {
            let mut r = json!({"index":7,"sink":1,"client":2,"name":"fixture.mic",
                "properties":{"object.serial": serial,"application.name":"Fixture"}});
            if let Some(bit) = mute { r["mute"] = json!(bit); }
            r
        };
        let snapshot = |raw| SettingsAudioSnapshot { server, policy: None, captures_idle: Some(true),
            nodes: audio_mixer::settings_audio_nodes(&serde_json::Value::Array(raw).to_string(),
                kind, server, Some("fixture.mic")).unwrap() };
        let unknown = snapshot(vec![entry(20,None)]);
        let reused = snapshot(vec![entry(20,Some(false)),entry(21,Some(true))]);
        for g in [&unknown,&reused] {
            for n in &g.nodes {
                assert!(matches!(audio_mute_row(g,n,mic,true,None),
                    Row::Info { value,.. } if value == t!("Mute status unavailable")),
                    "a passive readout has neither a thumb nor a dispatch closure");
            }
        }
        for bit in [false,true] {
            let g = snapshot(vec![entry(20,Some(bit))]);
            assert!(matches!(audio_mute_row(&g,&g.nodes[0],mic,true,None),
                Row::Toggle { on,enabled,.. } if on == bit && enabled == (!mic || !bit)));
            assert!(matches!(audio_mute_row(&g,&g.nodes[0],mic,false,None),
                Row::Toggle { on,enabled:false,.. } if on == bit));
            let late = SettingsAudioRequest { target:g.nodes[0].target.clone(),
                edit:SettingsAudioEdit::Mute {was:bit,to:!bit}};
            let next = snapshot(vec![entry(99,Some(bit))]);
            assert!(late.command_if_fresh(&next).is_none());
        }
    }
}

fn current_settings_audio_prefs(bp: &BigPicture, ui_sounds: bool) -> audio_mixer::AudioUiPrefs {
    audio_mixer::AudioUiPrefs { ui_sounds_enabled: ui_sounds, ..bp.settings.audio_prefs.sanitized() }
}

fn save_settings_audio_prefs(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, prefs: audio_mixer::AudioUiPrefs,
) -> bool {
    if f.app.demo || bp.page() != Page::Settings || bp.settings.section != AUDIO {
        return false;
    }
    let prefs = prefs.sanitized();
    if AUDIO_SETTINGS_PENDING.load(std::sync::atomic::Ordering::Acquire)
        && bp.settings.audio_prefs.sanitized().max_safe_volume_pct != prefs.max_safe_volume_pct {
        f.actions.push(Action::Toast(t!("Another audio change is pending").into()));
        return false;
    }
    // Persist before painting the new value; the existing controller cache
    // observes the atomic file replacement. Reset never writes a live gain,
    // mute, source, profile or capture command.
    if save_audio_prefs_to_disk(&prefs).is_err() {
        f.actions.push(Action::Toast(t!("Could not save audio settings. Nothing changed.").into()));
        return false;
    }
    bp.settings.audio_prefs = prefs;
    f.app.prefs.ui_nav_sounds = prefs.ui_sounds_enabled;
    super::super::nav_sound::publish_ui_sounds_preference(ctx, prefs.ui_sounds_enabled);
    ctx.request_repaint();
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AudioPrefUndo {
    previous: audio_mixer::AudioUiPrefs,
    applied: audio_mixer::AudioUiPrefs,
    until: Instant,
}

fn audio_reset_choice(
    undo: Option<AudioPrefUndo>, current: audio_mixer::AudioUiPrefs, now: Instant,
) -> (audio_mixer::AudioUiPrefs, bool) {
    match undo.filter(|ticket| ticket.until > now && ticket.applied == current) {
        Some(ticket) => (ticket.previous, true),
        None => (audio_mixer::AudioUiPrefs::default(), false),
    }
}

fn audio_reset_row(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Row {
    let id = Id::new(AUDIO_PREF_UNDO);
    let current = current_settings_audio_prefs(bp, f.app.prefs.ui_nav_sounds);
    let undo = ctx.data(|data| data.get_temp::<AudioPrefUndo>(id));
    let preview = audio_reset_choice(undo, current, Instant::now());
    let label = audio_reset_caption(preview.1);
    Row::Button {
        key: "audio-reset-settings".into(), icon: icons::REFRESH, label: label.into(),
        danger: false, checked: false,
        act: act(move |bp, f, ctx| {
            let live = current_settings_audio_prefs(bp, f.app.prefs.ui_nav_sounds);
            let now = Instant::now();
            let latest = ctx.data(|data| data.get_temp::<AudioPrefUndo>(id));
            let selected = audio_reset_choice(latest, live, now);
            if live != current || selected != preview || f.app.demo { return; }
            if selected.0 == live {
                f.actions.push(Action::Toast(t!("Audio settings are already at their defaults.").into()));
                return;
            }
            if save_settings_audio_prefs(bp, f, ctx, selected.0) {
                ctx.data_mut(|data| {
                    data.remove::<AudioPrefUndo>(id);
                    if !selected.1 {
                        data.insert_temp(id, AudioPrefUndo { previous: live, applied: selected.0,
                            until: now + Duration::from_secs(20) });
                    }
                });
                if !selected.1 { ctx.request_repaint_after(Duration::from_secs(20)); }
            }
        }),
    }
}

#[test]
fn w13_audio_reset_is_only_undoable_for_the_exact_applied_preferences() {
    let now = Instant::now();
    let defaults = audio_mixer::AudioUiPrefs::default();
    let prior = audio_mixer::AudioUiPrefs { ui_sounds_enabled: !defaults.ui_sounds_enabled, ..defaults };
    let ticket = AudioPrefUndo { previous: prior, applied: defaults, until: now + Duration::from_secs(2) };
    assert_eq!(audio_reset_choice(Some(ticket), defaults, now), (prior, true));
    assert_eq!(audio_reset_choice(Some(ticket), prior, now), (defaults, false));
    assert_eq!(audio_reset_choice(Some(ticket), defaults, ticket.until), (defaults, false));
}

pub(super) fn audio_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let now = Instant::now();
    let key = AudioVisitKey::current(bp, f, ctx);
    let graph_allowed = !f.app.demo && bp.page() == Page::Settings && bp.settings.section == AUDIO;
    let readback = &mut bp.settings.audio_readback;
    if graph_allowed {
        readback.observe_visit(key, ctx.cumulative_frame_nr(), now);
    } else {
        readback.retire();
    }
    if let Some(edit) = readback.poll() {
        let result = audio_edit_feedback(edit, |sink, dock| persist_confirmed_audio_sink(bp, sink, dock));
        // Exactly one outcome: a confirmed live route is not proof that its
        // remembered dock preference also reached disk.
        f.actions.push(Action::Toast(audio_feedback_text(result)));
    }
    if !bp.settings.audio_prefs_loaded && !f.app.demo {
        bp.settings.audio_prefs_loaded = true;
        bp.settings.audio_prefs = load_audio_prefs_from_disk();
    }
    let pending = AUDIO_SETTINGS_PENDING.load(std::sync::atomic::Ordering::Acquire);
    let busy = pending || settings_managed_audio_busy(bp);
    let now = Instant::now();
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let cached_generation = Some(bp.sys_status.controls.settings_output_generation());
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let projected_output_join = bp.settings.audio_readback.fresh(now)
        .and_then(|snapshot| snapshot.graph.as_ref().map(|graph| (snapshot, graph)))
        .is_some_and(|(snapshot, graph)| graph.verified.current(SettingsAudioKind::Output)
            .is_some_and(|node| bp.sys_status.controls.settings_output_matches(node,
                graph.output_port(&node.target), graph.output_epoch, snapshot.ticket.output_generation, now)));
    // Each due managed read is enqueued in the same update before choosing
    // a graph ticket. The published UI snapshot can lag that lock; it may
    // not authorize a control using the newer generation or mixer sample.
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let managed_reads = if graph_allowed {
        let observed = bp.settings.audio_readback.fresh(now).and_then(|s|
            s.graph.as_ref()?.verified.current(SettingsAudioKind::Input).map(|node| (s.observed_at, node)))
            .filter(|_| !busy);
        bp.system.request_settings_audio(ctx, !busy, !projected_output_join, observed, &bp.sys_status.controls)
    } else { None };
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let managed_generation = managed_reads.map(|r| r.output_generation);
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    let managed_generation = None;
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let (waiting_before, output_pending, mixer_pending) = managed_reads
        .map(|r| (r.waiting_before, r.output_pending, r.mixer_pending)).unwrap_or((false, false, false));
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    let (waiting_before, output_pending, mixer_pending) = (false, false, false);
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let coherent_generation = settings_audio_generation_matches(
        bp.settings.audio_readback.fresh(now).map(|s| s.ticket), cached_generation, managed_generation);
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let output_join = coherent_generation && projected_output_join
        && managed_reads.is_some_and(|r| r.output_projection_current);
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    let output_join = true;
    let readback = &mut bp.settings.audio_readback;
    let needs_probe = readback.needs_coherent_probe(now, waiting_before, graph_allowed && !busy && !output_join);
    if !busy && graph_allowed && needs_probe && let Some(ticket) =
        readback.issue_with_output_generation(now, managed_generation) {
        readback.rx = Some(start_audio_probe(f, ctx.clone(), ticket));
    }
    if graph_allowed { ctx.request_repaint_after(readback.repaint_in(now)); }
    let readback = &bp.settings.audio_readback;
    let snapshot = readback.fresh(now);
    let ticket = snapshot.map(|s| s.ticket);
    let graph = snapshot.and_then(|s| s.graph.as_ref());
    let live = graph.map(|s| &s.verified);
    let busy_or_unavailable = if busy { t!("Applying audio change…") } else if live.is_none() {
        if readback.rx.is_some() || output_pending || mixer_pending { t!("Checking audio devices…") } else { t!("Audio backend unavailable") }
    } else { "" };
    let ready = !busy && live.is_some() && graph_allowed;
    let output = live.and_then(|s| s.current(SettingsAudioKind::Output));
    let input = live.and_then(|s| s.current(SettingsAudioKind::Input));
    #[cfg(all(target_os="linux", target_arch="aarch64"))]
    let output_ready = ready && output_join && settings_master_volume_available(
        bp.sys_status.can_set_volume, bp.sys_status.volume_percent, output,
    );
    #[cfg(not(all(target_os="linux", target_arch="aarch64")))]
    let output_ready = ready && settings_master_volume_available(true, output.and_then(|n| n.volume), output);
    // Existing per-direction capability and physical identity checks still
    // apply after the same-generation published readback is confirmed.
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let output_mixer = SettingsMixerReadback {
        can_adjust: bp.sys_status.can_set_volume, target_known: output_join,
        level_known: bp.sys_status.volume_percent.is_some(), mute_known: output_join,
    };
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let input_mixer = SettingsMixerReadback {
        can_adjust: bp.sys_status.can_set_mic,
        target_known: coherent_generation && managed_reads.is_some_and(|r| r.mixer_projection_current)
            && bp.sys_status.controls.mic_source_id.is_some()
            && input.is_some_and(|node| bp.sys_status.controls.settings_mic_source_matches(node)),
        level_known: bp.sys_status.controls.mic_volume_pct.is_some(),
        mute_known: bp.sys_status.controls.mic_muted.is_some(),
    };
    #[cfg(not(all(target_os="linux", target_arch="aarch64")))]
    let (output_mixer, input_mixer) = (SettingsMixerReadback::GRAPH_ONLY, SettingsMixerReadback::GRAPH_ONLY);
    let input_ready = ready && input_mixer.managed_ready();
    let output_reason = output_mixer.reason_while_pending(output, readback.rx.is_some() || output_pending);
    let input_reason = input_mixer.reason_while_pending(input, readback.rx.is_some() || mixer_pending);
    let gain_reason = |mixer_reason: &'static str| {
        if busy_or_unavailable.is_empty() { mixer_reason } else { busy_or_unavailable }
    };
    let prefs = current_settings_audio_prefs(bp, f.app.prefs.ui_nav_sounds);
    let ceiling = prefs.max_safe_volume_pct;
    let mut out = vec![
        audio_gain_row(AUDIO_OUT_SLIDER, t!("Volume"), output, ceiling.min(100), output_ready, gain_reason(output_reason), ctx, ticket),
        audio_device_row("audio-output-device", steam_system_text("Output device", "Périphérique de sortie",
            "Dispositivo de salida", "Устройство вывода", "输出设备"), SettingsAudioKind::Output, live, ready, busy_or_unavailable, output_reason, ticket, ceiling),
        audio_gain_row(AUDIO_IN_SLIDER, t!("Microphone volume"), input,
            audio_mixer::MAX_VOLUME_PCT, input_ready, gain_reason(input_reason), ctx, ticket),
        audio_device_row("audio-input-source", steam_system_text("Input device", "Périphérique d'entrée",
            "Dispositivo de entrada", "Устройство ввода", "输入设备"), SettingsAudioKind::Input, live, input_ready, busy_or_unavailable, input_reason, ticket, ceiling),
        toggle_enabled("audio-ui-sounds", steam_system_text("Enable UI sounds", "Activer les sons de l’interface",
            "Activar sonidos de interfaz", "Включить звуки интерфейса", "启用 UI 音效"), "", prefs.ui_sounds_enabled, !f.app.demo,
            act(|bp, f, ctx| {
                let mut next = current_settings_audio_prefs(bp, f.app.prefs.ui_nav_sounds);
                next.ui_sounds_enabled = !next.ui_sounds_enabled;
                if save_settings_audio_prefs(bp, f, ctx, next) {
                    ctx.data_mut(|data| data.remove::<AudioPrefUndo>(Id::new(AUDIO_PREF_UNDO)));
                }
            })),
        audio_reset_row(bp, f, ctx),
    ];
    if let Some(snap) = live {
        if let Some(input) = input {
            out.push(audio_mute_row(snap, input, true, input_ready, ticket));
        }
        for stream in snap.nodes.iter().filter(|r| r.target.kind == SettingsAudioKind::Stream) {
            let id = stream.target.menu_key();
            let title = format!("{} · {}", t!("Per-app volume"), stream.label);
            let mut row = audio_gain_row("audio-app-volume", &title, Some(stream), ceiling, ready, busy_or_unavailable, ctx, ticket);
            if let Row::Choice {key, ..} = &mut row { *key = format!("audio-stream-{id}"); }
            out.push(row);
            out.push(audio_mute_row(snap, stream, false, ready, ticket));
        }
        // The Odin control worker gives an internal-speaker fallback its
        // own target-bound safety sequence; a generic Route does not do that.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if output_ready && let Some(current) = bp.sys_status.controls.current.as_ref()
            && bp.sys_status.controls.outputs.iter().any(|sink| sink.target != current.target)
            && let Some(output) = output {
            let native_target = current.target.clone();
            let verified_target = output.target.clone();
            out.push(Row::Button { key: "audio-fallback-output".into(), icon: icons::REFRESH,
                label: t!("Switch to fallback audio output").into(), danger: false, checked: false,
                act: act(move |bp, f, ctx| {
                    if f.app.demo || bp.page() != Page::Settings || bp.settings.section != AUDIO
                        || !output_ready || verified_target.serial == 0 || settings_managed_audio_busy(bp)
                        || AUDIO_SETTINGS_PENDING.load(std::sync::atomic::Ordering::Acquire)
                        || !bp.sys_status.can_set_volume
                        || !bp.sys_status.controls.current.as_ref().is_some_and(|current| current.target == native_target) {
                        return;
                    }
                    let key = AudioVisitKey::current(bp, f, ctx);
                    let now = Instant::now();
                    let readback = &mut bp.settings.audio_readback;
                    readback.observe_visit(key, ctx.cumulative_frame_nr(), now);
                    let Some(graph) = readback.fresh(now).filter(|snapshot| Some(snapshot.ticket) == ticket)
                        .and_then(|snapshot| snapshot.graph.as_ref())
                        .filter(|graph| graph.verified.current(SettingsAudioKind::Output)
                            .is_some_and(|current| current.target == verified_target
                                && bp.sys_status.controls.settings_output_matches(current,
                                    graph.output_port(&current.target),graph.output_epoch,
                                    ticket.and_then(|ticket|ticket.output_generation),now))) else { return; };
                    let server = graph.routes.server;
                    if settings_audio_peer().is_none_or(|(_, dev, ino)|
                        (dev, ino) != (server.socket_device, server.socket_inode)) {
                        readback.retire();
                        ctx.request_repaint();
                        return;
                    }
                    if bp.system.select_fallback_output(ctx) {
                        bp.settings.audio_readback.retire();
                        ctx.request_repaint();
                    } else {
                        f.actions.push(Action::Toast(t!("No fallback audio output available").into()));
                    }
                }),
            });
        } else if ready && let Some((previous, target, observed_mute)) = audio_fallback_output_target(snap) {
            let policy = snap.policy.clone();
            out.push(Row::Button { key: "audio-fallback-output".into(), icon: icons::REFRESH,
                label: t!("Switch to fallback audio output").into(), danger: false, checked: false,
                act: act(move |bp, f, ctx| {
                    if !ready { return; }
                    let request = if let Some(policy) = policy.as_ref().filter(|p| p.includes(&target)) {
                        audio_device_pick_request(SettingsAudioKind::Output, previous, policy, target, ceiling, observed_mute)
                    } else {
                        SettingsAudioRequest { target, edit: SettingsAudioEdit::Route { previous } }
                    };
                    submit_settings_audio(bp, f, ctx, ticket, request);
                }),
            });
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if let Some((previous, target, _)) = audio_fallback_output_target(snap) {
            out.push(Row::Button { key: "audio-fallback-output".into(), icon: icons::REFRESH,
                label: t!("Switch to fallback audio output").into(), danger: false, checked: false,
                act: act(move |bp, f, ctx| {
                    if ready { submit_settings_audio(bp, f, ctx, ticket, SettingsAudioRequest { target,
                        edit: SettingsAudioEdit::Route { previous } }); }
                }),
            });
        }
        if let Some(bts) = graph.map(|s| &s.bt_cards) {
            for card in bts {
                let node = verified_settings_bt_card(snap, &card.card_name);
                let confirmed_active = node.and_then(|node| node.active_profile.as_deref());
                let codec_known = !card.active_profile.is_empty()
                    && confirmed_active == Some(card.active_profile.as_str());
                out.push(Row::Info { label: format!("{} · {}", t!("Bluetooth audio codec"), card.device_name),
                    value: if codec_known { format!("{} · {}", card.active_codec.label(), card.active_mode_label(false)) }
                        else { t!("Unknown").into() } });
                if card.profiles.len() <= 1 { continue; }
                let label = format!("{} · {}", t!("Bluetooth audio profile"), card.device_name);
                let Some(node) = node else {
                    out.push(Row::Info { label, value: t!("Unknown").into() });
                    continue;
                };
                let Some(active) = confirmed_active else {
                    out.push(Row::Info { label, value: t!("Unknown").into() });
                    continue;
                };
                let Some(current_idx) = unique_bt_active_profile(&card.profiles, active, |p| p.name.as_str()) else {
                    out.push(Row::Info { label, value: t!("Unknown").into() });
                    continue;
                };
                let current = &card.profiles[current_idx];
                let value = if current.description.is_empty() { current.name.clone() }
                    else { audio_profile_label(&current.description) };
                let active = active.to_owned();
                let profiles = card.profiles.iter().filter(|option| option.available && node.profiles.contains(&option.name)
                    && unique_bt_active_profile(&card.profiles, &option.name, |p| p.name.as_str()).is_some())
                    .map(|option| (option.name.clone(), if option.description.is_empty() { option.name.clone() }
                        else { audio_profile_label(&option.description) })).collect::<Vec<_>>();
                let selected = unique_bt_active_profile(&profiles, &active, |(key, _)| key.as_str());
                let editable = ready && snap.captures_idle == Some(true)
                    && profiles.iter().any(|(name, _)| name != &active);
                let menu = if editable { profiles.clone() } else { Vec::new() };
                let target = node.target.clone();
                let why = if editable { "" } else if !busy_or_unavailable.is_empty() { busy_or_unavailable }
                    else if snap.captures_idle != Some(true) { t!("Input selection is unavailable while capture is active or unverified.") }
                    else { t!("Audio backend unavailable") };
                out.push(choice(format!("audio-bt-profile-{}", target.menu_key()), &label, why, value, true, true,
                    keyed_menu_step(menu, selected, move |bp, f, ctx, change| {
                        if editable && let ChoiceChange::Pick(index) = change
                            && let Some((picked, _)) = profiles.get(index) && picked != &active {
                            submit_settings_audio(bp, f, ctx, ticket, SettingsAudioRequest { target,
                                edit: SettingsAudioEdit::Profile { was: active, to: picked.clone() } });
                        }
                    })));
            }
        }
    }
    out.push(toggle_enabled("audio-unplug-mute", t!("Auto-mute on unplug"),
        t!("Automatically mute built-in speakers when headphones disconnect."), prefs.auto_mute_on_unplug, !f.app.demo,
        act(|bp, f, ctx| {
            let mut next = current_settings_audio_prefs(bp, f.app.prefs.ui_nav_sounds);
            next.auto_mute_on_unplug = !next.auto_mute_on_unplug;
            if save_settings_audio_prefs(bp, f, ctx, next) {
                ctx.data_mut(|data| data.remove::<AudioPrefUndo>(Id::new(AUDIO_PREF_UNDO)));
            }
        })));
    out.push(choice("audio-safe-ceiling", t!("Max safe volume"), t!("Limit maximum output volume (50%–150%)."),
        format!("{ceiling}%"), f.app.demo || ceiling <= 50, f.app.demo || ceiling >= 150,
        step_act(|bp, f, ctx, delta| {
            let mut next = current_settings_audio_prefs(bp, f.app.prefs.ui_nav_sounds);
            let previous = next.max_safe_volume_pct;
            next.max_safe_volume_pct = step_nearest_u8(&SAFE_VOLUME_STEPS_PCT, previous, delta);
            if next.max_safe_volume_pct == previous { return; }
            if save_settings_audio_prefs(bp, f, ctx, next) {
                // Preserve the explicitly edited safety ceiling's managed clamp.
                // Reset / undo and unrelated preference toggles never take this path.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !settings_managed_audio_busy(bp) {
                    bp.system.set_audio_prefs(next, ctx);
                    bp.settings.audio_readback.retire();
                    ctx.request_repaint();
                }
                ctx.data_mut(|data| data.remove::<AudioPrefUndo>(Id::new(AUDIO_PREF_UNDO)));
            }
        })));
    out
}

fn unique_bt_active_profile<T>(profiles: &[T], active: &str, name: impl Fn(&T) -> &str) -> Option<usize> {
    if active.is_empty() { return None; }
    let mut matches = profiles.iter().enumerate().filter(|(_, profile)| name(profile) == active);
    let (first, _) = matches.next()?;
    matches.next().is_none().then_some(first)
}

const BT_SCAN_KEY: &str = "bt-scan";
const BT_SCAN_STOP_KEY: &str = "bt-scan-stop";
const BT_REFRESH_KEY: &str = "bt-refresh";

fn bluetooth_refresh_label() -> &'static str { t!("Refresh Bluetooth devices") }
fn bluetooth_status_label() -> &'static str { t!("Bluetooth devices") }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BluetoothListState {
    Visible, Filtered, EmptyPaired, EmptyAll, Starting, Scanning, Stopping,
    Unknown, AdapterUnavailable, DaemonNotRunning, PermissionDenied, ControllerMissing, ProbeTimedOut, Blocked, Off,
}

impl BluetoothListState {
    fn recovery_only(self) -> bool {
        matches!(self, Self::Unknown | Self::AdapterUnavailable | Self::DaemonNotRunning | Self::PermissionDenied
            | Self::ControllerMissing | Self::ProbeTimedOut | Self::Off | Self::Blocked)
    }
}

fn bt_device_visible(dev: &bluez_manager::BluetoothDeviceInfo, show_all: bool) -> bool {
    show_all || dev.paired || dev.connected
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtDeviceListGroup { PairedOrConnected, Available }

fn bt_device_group(dev: &bluez_manager::BluetoothDeviceInfo) -> BtDeviceListGroup {
    if dev.paired || dev.connected { BtDeviceListGroup::PairedOrConnected } else { BtDeviceListGroup::Available }
}

fn bt_grouped_devices(devices: &[bluez_manager::BluetoothDeviceInfo], show_all: bool)
    -> [Vec<&bluez_manager::BluetoothDeviceInfo>; 2] {
    let (saved, available) = devices.iter().filter(|dev| bt_device_visible(dev, show_all))
        .partition(|dev| bt_device_group(dev) == BtDeviceListGroup::PairedOrConnected);
    [saved, available]
}

fn bt_group_label(group: BtDeviceListGroup) -> String {
    match group {
        BtDeviceListGroup::PairedOrConnected => format!("{} / {}", t!("Paired"), t!("Connected")),
        BtDeviceListGroup::Available => steam_system_text("Available to pair",
            "Disponibles pour l’association", "Disponibles para emparejar", "Доступны для сопряжения",
            "可配对的设备").to_owned(),
    }
}

fn bt_group_heading(group: BtDeviceListGroup) -> Row {
    // An ordinary Info row, not a focus stop or an action.
    Row::Info { label: bt_group_label(group), value: String::new() }
}

/// Only the two generated group headings carry an empty value in Bluetooth
/// rows. A device without an action witness carries a nonempty error value.
pub(super) fn bluetooth_group_heading(label: &str, value: &str) -> bool {
    value.is_empty() && [BtDeviceListGroup::PairedOrConnected, BtDeviceListGroup::Available]
        .into_iter().any(|group| bt_group_label(group) == label)
}

fn bt_device_icon(kind: bluez_manager::BluetoothDeviceKind) -> &'static str {
    use bluez_manager::BluetoothDeviceKind::*;
    match kind {
        Controller => icons::CONTROLLER,
        Keyboard => icons::KEYBOARD,
        Audio => icons::SPEAKER_HIGH,
        Computer => icons::DESKTOP,
        Generic | Mouse | Phone => icons::LINK,
    }
}

fn bt_type_label(kind: bluez_manager::BluetoothDeviceKind) -> Option<&'static str> {
    use bluez_manager::BluetoothDeviceKind::*;
    Some(match kind {
        Controller => t!("Controller"),
        Keyboard => t!("Keyboard"),
        Mouse => steam_system_text("Mouse", "Souris", "Ratón", "Мышь", "鼠标"),
        Audio => t!("Audio"),
        Computer => steam_system_text("Computer", "Ordinateur", "Ordenador", "Компьютер", "电脑"),
        Phone => steam_system_text("Phone", "Téléphone", "Teléfono", "Телефон", "手机"),
        Generic => return None,
    })
}

fn bt_typed_status(status: String, kind: bluez_manager::BluetoothDeviceKind) -> String {
    match bt_type_label(kind) {
        Some(kind) => format!("{status} · {kind}"),
        None => status,
    }
}

fn bt_radio_blocked(snap: &BluetoothProbeSnapshot) -> bool {
    let blocked = snap.adapter.hard_blocked || bluez_manager::find_bluetooth_rfkill(&snap.rfkill)
        .is_some_and(|entry| entry.hard_blocked || entry.soft_blocked);
    #[cfg(any(target_os = "linux", test))]
    let blocked = blocked || snap.adapter.soft_blocked;
    blocked
}

// The displayed collection and its empty reason have the same predicate.
// Unpaired-but-connected is still a real Disconnect row. A missing or stale
// publication is never proof of an empty available device list.
fn bluetooth_list_state(snapshot: Option<&BluetoothProbeSnapshot>, show_all: bool,
    scan: Option<bluez_manager::DiscoveryStatus>) -> BluetoothListState {
    use bluez_manager::DiscoveryStatus;
    use BluetoothListState::*;
    let Some(snap) = snapshot else { return Unknown; };
    if bt_radio_blocked(snap) { return Blocked; }
    if !snap.available {
        return match snap.failure {
            Some(bluez_manager::BtNativeFailure::DaemonNotRunning) => DaemonNotRunning,
            Some(bluez_manager::BtNativeFailure::PermissionDenied) => PermissionDenied,
            Some(bluez_manager::BtNativeFailure::ControllerMissing) => ControllerMissing,
            Some(bluez_manager::BtNativeFailure::TimedOut) => ProbeTimedOut,
            _ => AdapterUnavailable,
        };
    }
    if !snap.adapter.powered { return Off; }
    if snap.devices.iter().any(|dev| bt_device_visible(dev, show_all)) { return Visible; }
    match scan {
        Some(DiscoveryStatus::Starting) => Starting,
        Some(DiscoveryStatus::Started { .. }) => Scanning,
        Some(DiscoveryStatus::Stopping) => Stopping,
        // Discovered rows hidden by the saved-only filter are not proof that
        // discovery has stopped. Show that filter hint only when idle.
        _ if !snap.devices.is_empty() => Filtered,
        _ if show_all => EmptyAll,
        _ => EmptyPaired,
    }
}

fn bluetooth_empty_text(state: BluetoothListState) -> Option<&'static str> {
    use BluetoothListState::*;
    Some(match state {
        Visible => return None,
        Filtered => steam_system_text("No paired or connected devices. Turn on Show all devices to see discovered devices.",
            "Aucun appareil associé ou connecté. Activez Afficher tous les appareils pour voir les appareils détectés.",
            "No hay dispositivos emparejados ni conectados. Activa mostrar todos los dispositivos para ver los detectados.",
            "Нет сопряжённых или подключённых устройств. Включите показ всех устройств, чтобы увидеть найденные.",
            "没有已配对或已连接的设备。开启显示所有设备即可查看已发现的设备。"),
        EmptyPaired => steam_system_text("No paired or connected devices.",
            "Aucun appareil associé ou connecté.", "No hay dispositivos emparejados ni conectados.",
            "Нет сопряжённых или подключённых устройств.", "没有已配对或已连接的设备。"),
        EmptyAll => steam_system_text("No Bluetooth devices found.",
            "Aucun appareil Bluetooth détecté.", "No se encontraron dispositivos Bluetooth.",
            "Устройства Bluetooth не найдены.", "未发现蓝牙设备。"),
        Starting => steam_system_text("Starting Bluetooth scan…", "Démarrage de la recherche Bluetooth…",
            "Iniciando búsqueda Bluetooth…", "Запуск поиска Bluetooth…", "正在启动蓝牙扫描…"),
        Scanning => steam_system_text("Scanning for Bluetooth devices…", "Recherche d’appareils Bluetooth…",
            "Buscando dispositivos Bluetooth…", "Поиск устройств Bluetooth…", "正在扫描蓝牙设备…"),
        Stopping => steam_system_text("Stopping Bluetooth scan…", "Arrêt de la recherche Bluetooth…",
            "Deteniendo la búsqueda Bluetooth…", "Остановка поиска Bluetooth…", "正在停止蓝牙扫描…"),
        Unknown => steam_system_text("Bluetooth device status unknown. Checking devices…",
            "État des appareils Bluetooth inconnu. Vérification…", "Estado de dispositivos Bluetooth desconocido. Comprobando…",
            "Состояние устройств Bluetooth неизвестно. Проверка…", "蓝牙设备状态未知，正在检查…"),
        AdapterUnavailable => steam_system_text("Bluetooth adapter unavailable.", "Adaptateur Bluetooth indisponible.",
            "Adaptador Bluetooth no disponible.", "Адаптер Bluetooth недоступен.", "蓝牙适配器不可用。"),
        DaemonNotRunning => steam_system_text("Bluetooth service is not running.", "Le service Bluetooth n’est pas démarré.",
            "El servicio Bluetooth no está en ejecución.", "Служба Bluetooth не запущена.", "蓝牙服务未运行。"),
        PermissionDenied => steam_system_text("Bluetooth access denied.", "Accès Bluetooth refusé.",
            "Acceso Bluetooth denegado.", "Доступ к Bluetooth запрещён.", "无权读取蓝牙状态。"),
        ControllerMissing => steam_system_text("Bluetooth controller not found.", "Contrôleur Bluetooth introuvable.",
            "No se encontró el controlador Bluetooth.", "Контроллер Bluetooth не найден.", "未发现蓝牙控制器。"),
        ProbeTimedOut => steam_system_text("Bluetooth status check timed out.", "Délai de vérification Bluetooth dépassé.",
            "Se agotó el tiempo de comprobación Bluetooth.", "Время проверки Bluetooth истекло.", "读取蓝牙状态超时。"),
        Blocked => t!("Bluetooth adapter is blocked"),
        Off => steam_system_text("Bluetooth is turned off.", "Le Bluetooth est désactivé.",
            "Bluetooth está desactivado.", "Bluetooth выключен.", "蓝牙已关闭。"),
    })
}

fn push_bluetooth_empty(rows: &mut Vec<Row>, state: BluetoothListState) {
    if let Some(value) = bluetooth_empty_text(state) {
        rows.push(Row::Info { label: bluetooth_status_label().into(), value: value.into() });
    }
}

#[cfg(test)]
mod w28_bluetooth_list_tests {
    use super::*;
    use bluez_manager::{BluetoothAdapterState, BluetoothDeviceInfo, DiscoveryStatus};
    use BluetoothListState::*;

    fn device(mac: &str, paired: bool, connected: bool) -> BluetoothDeviceInfo {
        BluetoothDeviceInfo { mac: mac.into(), name: "Synthetic same name".into(),
            kind: bluez_manager::BluetoothDeviceKind::Generic, paired, connected, rssi: None, battery_pct: None }
    }

    fn snapshot(devices: Vec<BluetoothDeviceInfo>) -> BluetoothProbeSnapshot {
        BluetoothProbeSnapshot { adapter: BluetoothAdapterState { powered: true, ..Default::default() },
            devices, available: true, ..Default::default() }
    }

    #[test]
    fn w28_bluetooth_visible_filter_and_show_all_share_actual_collection() {
        let discovered = device("02:00:00:00:00:01", false, false);
        let paired = device("02:00:00:00:00:02", true, false);
        let temporary = device("02:00:00:00:00:03", false, true);
        let only_discovered = snapshot(vec![discovered.clone()]);
        assert_eq!(bluetooth_list_state(Some(&only_discovered), false, None), Filtered);
        assert!(bluetooth_empty_text(Filtered).is_some());
        assert_eq!(bluetooth_list_state(Some(&only_discovered), true, None), Visible);
        assert!(bluetooth_empty_text(Visible).is_none());
        let mixed = snapshot(vec![temporary.clone(), paired.clone(), discovered.clone()]);
        let shown: Vec<_> = mixed.devices.iter().filter(|dev| bt_device_visible(dev, false)).map(|dev| dev.mac.as_str()).collect();
        assert_eq!(shown, [temporary.mac.as_str(), paired.mac.as_str()]);
        assert_eq!(bluetooth_list_state(Some(&mixed), false, None), Visible);
        assert_eq!(BtRowAction::for_device(temporary.paired, temporary.connected), BtRowAction::Disconnect);
        assert_ne!(bt_origin(&paired.mac), bt_origin(&temporary.mac));
        assert_ne!(bt_origin(&discovered.mac), bt_origin(&temporary.mac));
        assert_eq!(mixed.devices.iter().filter(|dev| bt_device_visible(dev, true)).count(), 3);
    }

    #[test]
    fn w50_bluetooth_groups_keep_same_name_targets_and_actual_type_separate() {
        use bluez_manager::BluetoothDeviceKind::*;
        let mut nearby = device("02:00:00:00:00:01", false, false);
        let mut saved = device("02:00:00:00:00:02", true, false);
        let mut connected = device("02:00:00:00:00:03", false, true);
        nearby.kind = Audio;
        saved.kind = Keyboard;
        connected.kind = Controller;
        let mixed = [nearby, saved, connected];
        let [known, other] = bt_grouped_devices(&mixed, true);
        assert_eq!(known.iter().map(|d| d.mac.as_str()).collect::<Vec<_>>(),
            [mixed[1].mac.as_str(), mixed[2].mac.as_str()]);
        assert_eq!(other[0].mac, mixed[0].mac);
        let [known, other] = bt_grouped_devices(&mixed, false);
        assert_eq!(known.len(), 2);
        assert!(other.is_empty());
        assert!(matches!(bt_group_heading(BtDeviceListGroup::PairedOrConnected),
            Row::Info { label, value } if !label.is_empty() && value.is_empty()));
        assert_eq!(bt_device_icon(Controller), icons::CONTROLLER);
        assert_eq!(bt_device_icon(Keyboard), icons::KEYBOARD);
        assert_eq!(bt_device_icon(Generic), icons::LINK);
        assert_eq!(bt_typed_status("Synthetic action".into(), Generic), "Synthetic action");
        assert!(bt_typed_status("Synthetic action".into(), Keyboard).contains(t!("Keyboard")));
        assert_eq!(BtRowAction::for_device(mixed[2].paired, mixed[2].connected), BtRowAction::Disconnect);
        assert_ne!(bt_origin(&mixed[1].mac), bt_origin(&mixed[2].mac));
    }

    #[test]
    fn w48_saved_filter_does_not_hide_active_discovery_or_soft_block() {
        let discovered = device("02:00:00:00:00:01", false, false);
        let mut snap = snapshot(vec![discovered]);
        let at = Instant::now();
        assert_eq!(bluetooth_list_state(Some(&snap), false, None), Filtered);
        for (scan, expected) in [
            (DiscoveryStatus::Starting, Starting),
            (DiscoveryStatus::Started { at, deadline: at + Duration::from_secs(15) }, Scanning),
            (DiscoveryStatus::Stopping, Stopping),
        ] {
            assert_eq!(bluetooth_list_state(Some(&snap), false, Some(scan)), expected);
            assert_eq!(bluetooth_list_state(Some(&snap), true, Some(scan)), Visible);
        }
        snap.adapter.soft_blocked = true;
        assert!(bt_radio_blocked(&snap));
        assert_eq!(bluetooth_list_state(Some(&snap), true, Some(DiscoveryStatus::Starting)), Blocked);
    }

    #[test]
    fn w52_native_probe_reason_and_readonly_recovery_are_distinct() {
        use bluez_manager::BtNativeFailure as F;
        let mut snap = snapshot(vec![]);
        snap.available = false;
        let mut texts = std::collections::BTreeSet::new();
        for (fault, expected) in [(F::DaemonNotRunning, DaemonNotRunning), (F::PermissionDenied, PermissionDenied),
            (F::ControllerMissing, ControllerMissing), (F::TimedOut, ProbeTimedOut), (F::Failed, AdapterUnavailable)]
        {
            snap.failure = Some(fault);
            let state = bluetooth_list_state(Some(&snap), true, None);
            assert_eq!(state, expected);
            assert!(texts.insert(bluetooth_empty_text(state).unwrap()));
            let mut rows = probe_controls();
            assert!(project_bluetooth_recovery_rows(&mut rows, state, None, false));
            assert!(rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == BT_REFRESH_KEY)));
            assert!(!rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == BT_SCAN_KEY)));
        }
        snap.adapter.hard_blocked = true;
        assert_eq!(bluetooth_list_state(Some(&snap), true, None), Blocked);
    }

    #[test]
    fn w28_bluetooth_empty_scan_unknown_unavailable_and_off_have_distinct_status() {
        let empty = snapshot(vec![]);
        assert_eq!(bluetooth_list_state(None, false, None), Unknown);
        assert_eq!(bluetooth_list_state(Some(&empty), false, None), EmptyPaired);
        assert_eq!(bluetooth_list_state(Some(&empty), true, None), EmptyAll);
        assert_eq!(bluetooth_list_state(Some(&empty), false, Some(DiscoveryStatus::Starting)), Starting);
        let at = Instant::now();
        assert_eq!(bluetooth_list_state(Some(&empty), false,
            Some(DiscoveryStatus::Started { at, deadline: at + Duration::from_secs(15) })), Scanning);
        assert_eq!(bluetooth_list_state(Some(&empty), false, Some(DiscoveryStatus::Stopping)), Stopping);
        let mut unavailable = empty.clone(); unavailable.available = false;
        assert_eq!(bluetooth_list_state(Some(&unavailable), true, None), AdapterUnavailable);
        let mut off = empty.clone(); off.adapter.powered = false;
        assert_eq!(bluetooth_list_state(Some(&off), true, None), Off);
        let mut blocked = empty.clone(); blocked.adapter.hard_blocked = true;
        assert_eq!(bluetooth_list_state(Some(&blocked), true, None), Blocked);
        // Same rendering helper emits one info row for each nonempty status
        // and does not register a false device or an extra row if visible.
        let mut rows = Vec::new();
        push_bluetooth_empty(&mut rows, EmptyPaired);
        assert_eq!(rows.len(), 1);
        assert!(matches!(&rows[0], Row::Info { label, value } if label == bluetooth_status_label() && !value.is_empty()));
        push_bluetooth_empty(&mut rows, Visible);
        assert_eq!(rows.len(), 1);
        let labels = [Filtered, EmptyPaired, EmptyAll, Starting, Scanning, Stopping, Unknown, AdapterUnavailable, Blocked, Off]
            .map(|s| bluetooth_empty_text(s).unwrap());
        assert_eq!(labels.iter().collect::<std::collections::BTreeSet<_>>().len(), labels.len());
    }

    #[test]
    fn w53_bt_scan_start_failure_survives_empty_probe_and_retires_exact_visit() {
        use bluez_manager::{BluetoothScanSession, DiscoveryOutcome::{Cancelled, Ended, StartRejected, StartTimedOut}};
        let ctx = egui::Context::default();
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let visit = observe_bt_device_visit_scope(&ctx, scope, true);
        assert!(visit.is_some());
        let empty = snapshot(vec![]);
        let filtered = snapshot(vec![device("02:00:00:00:00:01", false, false)]);
        for (outcome, reason) in [(StartRejected, BtScanStartFailure::Rejected),
            (StartTimedOut, BtScanStartFailure::TimedOut)]
        {
            let scan = BluetoothScanSession::new_default();
            let worker = scan.worker();
            let started = Instant::now();
            begin_bt_scan_feedback(&ctx, scope, visit, &worker);
            assert_eq!(scan.status_at(started), DiscoveryStatus::Starting);
            assert_eq!(observe_bt_scan_feedback(&ctx, scope, visit, Some(&worker),
                Some(scan.status_at(started)), started), None);
            assert_eq!(bluetooth_list_state(Some(&empty), true, Some(DiscoveryStatus::Starting)), Starting);
            worker.finish(outcome); // Actual synthetic worker terminal receipt, no BlueZ call.
            assert_eq!(observe_bt_scan_feedback(&ctx, scope, visit, Some(&worker),
                Some(scan.status_at(started)), started), Some((reason, BT_SCAN_START_FEEDBACK_TTL)));
            drop(scan);
            let later = started + Duration::from_millis(5);
            // An ordinary read-only probe can arrive after the scan handle is retired.
            let current = observe_bt_scan_feedback(&ctx, scope, visit, None, None, later);
            assert_eq!(current.map(|(value, _)| value), Some(reason));
            for (probe, show_all) in [(Some(&empty), true), (Some(&empty), false), (Some(&filtered), false)] {
                let state = bluetooth_list_state(probe, show_all, None);
                for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                    let mut rows = probe_controls();
                    let controls = rows.len();
                    push_bt_list_and_scan_feedback(&mut rows, state, None, bt_scan_failure_row(state, Some(reason), lang));
                    assert_eq!(rows.len(), controls + 1);
                    assert!(matches!(rows.last(), Some(Row::Info { label, value })
                        if label == i18n::tr_for_language(lang, "Scan for devices") && value == reason.text(lang)));
                    assert!(rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == BT_REFRESH_KEY)));
                    assert_ne!(Some(reason.text(lang)), bluetooth_empty_text(state));
                }
            }
            assert!(bt_scan_failure_row(Unknown, Some(reason), i18n::Lang::English).is_some());
            for state in [Blocked, PermissionDenied, Off, ControllerMissing, AdapterUnavailable] {
                assert!(bt_scan_failure_row(state, Some(reason), i18n::Lang::English).is_none());
            }
            assert_eq!(observe_bt_scan_feedback(&ctx, scope, visit, None, None,
                started + BT_SCAN_START_FEEDBACK_TTL), None);
        }

        // Replacement during Starting cannot turn the old worker into a new receipt.
        let old = BluetoothScanSession::new_default();
        begin_bt_scan_feedback(&ctx, scope, visit, &old.worker());
        old.worker().finish(StartRejected);
        let next = BluetoothScanSession::new_default();
        let now = Instant::now();
        assert_eq!(observe_bt_scan_feedback(&ctx, scope, visit, Some(&next.worker()),
            Some(old.status_at(now)), now), None);
        for outcome in [Cancelled, Ended] {
            let next = BluetoothScanSession::new_default();
            let worker = next.worker();
            begin_bt_scan_feedback(&ctx, scope, visit, &worker);
            if outcome == Cancelled { next.stop(); }
            worker.finish(outcome);
            assert_eq!(observe_bt_scan_feedback(&ctx, scope, visit, Some(&worker),
                Some(next.status_at(now)), now), None);
            let mut rows = Vec::new();
            push_bt_list_and_scan_feedback(&mut rows, EmptyAll, None, None);
            assert!(matches!(rows.as_slice(), [Row::Info {value, ..}]
                if Some(value.as_str()) == bluetooth_empty_text(EmptyAll)));
        }

        begin_bt_scan_feedback(&ctx, scope, visit, &old.worker());
        assert!(observe_bt_scan_feedback(&ctx, scope, visit, Some(&old.worker()),
            Some(old.status_at(now)), now).is_some());
        // The child/covered ROOT surface cannot borrow the old terminal receipt,
        // and reopening the same page/owner after its retirement does not replay it.
        let covered = observe_bt_device_visit_scope(&ctx, scope, false);
        assert_eq!(observe_bt_scan_feedback(&ctx, scope, covered, None, None, now), None);
        let returned = observe_bt_device_visit_scope(&ctx, scope, true);
        assert_ne!(returned, visit);
        assert_eq!(observe_bt_scan_feedback(&ctx, scope, returned, Some(&old.worker()),
            Some(old.status_at(now)), now), None);
    }

    #[test]
    fn w53_bt_scan_start_failure_paints_passive_en_and_zh_at_100_and_150_percent() {
        fn has_value(shape: &egui::Shape, expected: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text == expected && !text.galley.elided,
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_value(shape, expected)),
                _ => false,
            }
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 400.0));
        for (lang, expected) in [(i18n::Lang::English, "Bluetooth scan could not start."),
            (i18n::Lang::SimplifiedChinese, "无法开始蓝牙扫描。")]
        {
            for scale in [1.0, 1.5] {
                let row = bt_scan_failure_row(EmptyPaired, Some(BtScanStartFailure::Rejected), lang).unwrap();
                let Row::Info { label, value } = row else { panic!("scan readout is not an action"); };
                assert_eq!(value, expected);
                let mut fits = false;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let width = 250.0;
                    let inset = steam_skin_settings::settings_field_inset(width, scale);
                    let inner = width - inset * 2.0;
                    let title = SettingsPageLayout::layout_wrapped(ui.painter(), &label,
                        w::font_semibold(16.0 * scale), egui::Color32::WHITE, inner, 4);
                    let detail = SettingsPageLayout::layout_wrapped(ui.painter(), &value,
                        w::font_semibold(15.0 * scale), egui::Color32::WHITE, inner, 4);
                    let height = SettingsPageLayout::steam_wrapped_info_row_height(title.size().y, detail.size().y, scale);
                    let rect = Rect::from_min_size(pos2(30.0, 50.0), vec2(width, height));
                    fits = screen.contains_rect(rect) && detail.size().x <= inner + 1.0;
                    steam_skin_settings::paint_wrapped_settings_info(ui.painter(), rect, inset, title, detail, scale);
                });
                textures.finish(&mut output);
                assert!(fits);
                assert!(output.shapes.iter().any(|shape| has_value(&shape.shape, expected)));
            }
        }
    }

    fn probe_controls() -> Vec<Row> {
        vec![
            toggle_enabled("bt-power", "Bluetooth", "", false, false, act(|_, _, _| {})),
            toggle_enabled("bt-show-all", "Show all devices", "", false, false, act(|_, _, _| {})),
            Row::Button {
                key: BT_SCAN_KEY.into(), icon: icons::SEARCH, label: "Synthetic Scan".into(),
                danger: false, checked: false, act: act(|_, _, _| {}),
            },
            bluetooth_refresh_row(),
        ]
    }

    #[test]
    fn w50_bluetooth_heading_and_quiet_off_are_exact_non_action_projections() {
        for group in [BtDeviceListGroup::PairedOrConnected, BtDeviceListGroup::Available] {
            let Row::Info { label, value } = bt_group_heading(group) else { panic!("heading") };
            assert!(bluetooth_group_heading(&label, &value));
            // Even a device named identically keeps its actual status row.
            assert!(!bluetooth_group_heading(&label, "Synthetic device status"));
        }
        assert!(!bluetooth_group_heading("Synthetic unrelated title", ""));
        let mut off = snapshot(vec![]);
        off.adapter.powered = false;
        assert!(!bluetooth_quiet_off(None, false));
        assert!(!bluetooth_quiet_off(Some(&off), false)); // no controller witness
        off.rfkill.push(bluez_manager::RfkillEntry {
            index: 0, name: "hci0".into(), raw_type: "bluetooth".into(),
            kind: bluez_manager::RfkillKind::Bluetooth, soft_blocked: false, hard_blocked: false,
        });
        assert!(bluetooth_quiet_off(Some(&off), false));
        assert!(!bluetooth_quiet_off(Some(&off), true));
        let mut rows = probe_controls();
        if let Row::Toggle { enabled, .. } = &mut rows[0] { *enabled = true; }
        assert!(project_bluetooth_recovery_rows(&mut rows, Off, None, true));
        assert!(bluetooth_quiet_off_rows(&rows));
        assert_eq!(rows.len(), 3);
        assert!(matches!(rows.last(), Some(Row::Button { key, .. }) if key == BT_REFRESH_KEY));
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let rendered = settings_rows_for_skin(&bp, rows, true);
        assert_eq!(rendered.len(), 3);
        assert!(!rendered.iter().any(|row| matches!(row, Row::Button { key, .. }
            if key == bluetooth_overview::ENTRY_KEY)));
        let overview = bluetooth_overview::entry_id();
        bp.focus.current = Some(overview);
        bp.settings.last_focus = Some(overview);
        bp.settings.last_row_index = Some(0);
        retire_hidden_bluetooth_overview_focus(&mut bp);
        let refresh = bt_forget_refresh_origin();
        assert_eq!(bp.focus.current, Some(refresh));
        assert_eq!(bp.settings.last_focus, Some(refresh));
        assert!(bp.settings.last_row_index.is_none());
        let mut abnormal = probe_controls();
        if let Row::Toggle { enabled, .. } = &mut abnormal[0] { *enabled = true; }
        assert!(project_bluetooth_recovery_rows(&mut abnormal, Blocked, None, true));
        assert!(!bluetooth_quiet_off_rows(&abnormal));
        let rendered = settings_rows_for_skin(&bp, abnormal, true);
        assert!(rendered.iter().any(|row| matches!(row, Row::Button { key, .. }
            if key == bluetooth_overview::ENTRY_KEY)));
        off.rfkill[0].hard_blocked = true;
        assert!(!bluetooth_quiet_off(Some(&off), false));
        off.rfkill[0].hard_blocked = false;
        off.rfkill[0].soft_blocked = true;
        assert!(!bluetooth_quiet_off(Some(&off), false));
        off.rfkill[0].soft_blocked = false;
        off.available = false;
        assert!(!bluetooth_quiet_off(Some(&off), false));
    }

    #[test]
    fn w38_bluetooth_recovery_preserves_refresh_and_only_live_scan_control() {
        let mut unavailable = snapshot(vec![]);
        unavailable.available = false;
        let mut off = snapshot(vec![]);
        off.adapter.powered = false;
        let mut blocked = snapshot(vec![]);
        blocked.adapter.hard_blocked = true;
        let now = Instant::now();
        for (publication, expected) in [
            (None, Unknown),
            (Some(&unavailable), AdapterUnavailable),
            (Some(&off), Off),
            (Some(&blocked), Blocked),
        ] {
            for scan in [
                None, Some(DiscoveryStatus::Starting),
                Some(DiscoveryStatus::Started { at: now, deadline: now + Duration::from_secs(5) }),
                Some(DiscoveryStatus::Stopping),
            ] {
                let state = bluetooth_list_state(publication, true, scan);
                assert_eq!(state, expected);
                let mut rows = probe_controls();
                assert!(project_bluetooth_recovery_rows(&mut rows, state, scan, false));
                assert!(matches!(rows.last(), Some(Row::Info { value, .. })
                    if Some(value.as_str()) == bluetooth_empty_text(expected)));
                assert!(matches!(&rows[rows.len() - 2], Row::Button { key, icon, act: Act::Effect(_), .. }
                    if key == BT_REFRESH_KEY && *icon == icons::REFRESH));
                assert_eq!(rows.iter().filter(|row| matches!(row, Row::Button { key, .. }
                    if key == BT_SCAN_KEY)).count(), if scan.is_some() { 1 } else { 0 });
                assert!(matches!(&rows[0], Row::Toggle { key, enabled: false, .. } if key == "bt-power"));
                assert!(matches!(&rows[1], Row::Toggle { key, enabled: false, .. } if key == "bt-show-all"));
            }
        }

        let recovered = snapshot(vec![device("02:00:00:00:00:01", true, false)]);
        let state = bluetooth_list_state(Some(&recovered), true, None);
        assert_eq!(state, Visible);
        let mut rows = probe_controls();
        assert!(!project_bluetooth_recovery_rows(&mut rows, state, None, false));
        assert!(matches!(&rows[2], Row::Button { key, .. } if key == BT_SCAN_KEY));
        assert!(matches!(&rows[3], Row::Button { key, .. } if key == BT_REFRESH_KEY));
    }

    #[test]
    fn w38_bluetooth_refresh_keeps_right_pane_focus_at_supported_scales() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let ids = |state, scan| {
            let mut controls = probe_controls();
            project_bluetooth_recovery_rows(&mut controls, state, scan, false);
            settings_rows_for_skin(&bp, controls, true).iter().filter_map(|row| match row {
                Row::Button { key, .. } | Row::Toggle { key, .. } =>
                    Some(Id::unique(("bp-set-row", BLUETOOTH, key.as_str()))),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let active_ids = ids(Unknown, Some(DiscoveryStatus::Starting));
        let recovery_ids = ids(AdapterUnavailable, None);
        let healthy_ids = ids(Visible, None);
        let scan = Id::unique(("bp-set-row", BLUETOOTH, BT_SCAN_KEY));
        let refresh = bt_forget_refresh_origin();
        let scan_index = active_ids.iter().position(|id| *id == scan).unwrap();
        assert_eq!(SettingsPageLayout::resolve_row_focus(Some(scan), &active_ids, Some(scan_index)), Some(scan));
        let restored = SettingsPageLayout::resolve_row_focus(Some(scan), &recovery_ids, Some(scan_index)).unwrap();
        assert_eq!(restored, refresh);
        assert_eq!(SettingsPageLayout::resolve_row_focus(Some(refresh), &healthy_ids, None), Some(refresh));
        assert_eq!(recovery_ids.iter().filter(|id| **id == refresh).count(), 1);

        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(820.0, 680.0));
        for scale in [1.0, 1.25, 1.42, 1.50] {
            let rect = Rect::from_min_size(pos2(220.0, 90.0), vec2(420.0, 64.0 * scale));
            // Opening Settings retires its prior geometry. First present the
            // recovered row (retiring the old A), then press on that same
            // fully visible current row in a distinct frame.
            bp.focus.current = Some(restored);
            bp.focus.clear_page_geometry();
            for (press, expect_activation) in [(true, false), (false, false), (true, true)] {
                let mut activated = false;
                let mut edge = Some(press);
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, None, edge.take().unwrap_or(false));
                    let hit = SettingsPageLayout::steam_settings_row_item(
                        &mut bp.focus, ui, ui.painter(), restored, rect, screen, scale, false,
                    );
                    assert!(hit.focused && ui.clip_rect().contains_rect(rect));
                    assert_eq!(bp.focus.focused().map(|(actual, _)| actual), Some(rect));
                    activated |= hit.activated;
                });
                textures.finish(&mut output);
                // Exercise the host registration, never the Bluetooth effect.
                assert_eq!(activated, expect_activation, "refresh A receipt at scale {scale}");
            }
        }
    }
}

const BT_SCAN_START_FEEDBACK_TTL: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BtScanStartFailure { Rejected, TimedOut }

impl BtScanStartFailure {
    fn from_outcome(outcome: bluez_manager::DiscoveryOutcome) -> Option<Self> {
        match outcome {
            bluez_manager::DiscoveryOutcome::StartRejected => Some(Self::Rejected),
            bluez_manager::DiscoveryOutcome::StartTimedOut => Some(Self::TimedOut),
            _ => None,
        }
    }

    fn text(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::Rejected => steam_system_text_for(lang, "Bluetooth scan could not start.",
                "Impossible de lancer la recherche Bluetooth.", "No se pudo iniciar la búsqueda Bluetooth.",
                "Не удалось запустить поиск Bluetooth.", "无法开始蓝牙扫描。"),
            Self::TimedOut => i18n::tr_for_language(lang, "Bluetooth scan timed out"),
        }
    }
}

#[derive(Clone)]
enum BtScanStartFeedback {
    Awaiting(std::sync::Weak<bluez_manager::BluetoothDiscovery>),
    Failed { reason: BtScanStartFailure, observed_at: Instant },
}

#[derive(Clone)]
struct BtScanFeedbackVisit {
    scope: RadioSettingsVisit,
    visit: u64,
    state: BtScanStartFeedback,
}

fn bt_scan_feedback_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-bt-scan-start-feedback", ctx.viewport_id()))
}

fn begin_bt_scan_feedback(ctx: &egui::Context, scope: RadioSettingsVisit, visit: Option<u64>,
    worker: &std::sync::Arc<bluez_manager::BluetoothDiscovery>) {
    let key = bt_scan_feedback_key(ctx);
    ctx.data_mut(|data| {
        data.remove::<BtScanFeedbackVisit>(key);
        if let Some(visit) = visit {
            data.insert_temp(key, BtScanFeedbackVisit {
                scope, visit, state: BtScanStartFeedback::Awaiting(std::sync::Arc::downgrade(worker)),
            });
        }
    });
}

fn observe_bt_scan_feedback(ctx: &egui::Context, scope: RadioSettingsVisit, visit: Option<u64>,
    worker: Option<&std::sync::Arc<bluez_manager::BluetoothDiscovery>>,
    status: Option<bluez_manager::DiscoveryStatus>, now: Instant)
    -> Option<(BtScanStartFailure, Duration)>
{
    let key = bt_scan_feedback_key(ctx);
    ctx.data_mut(|data| {
        let mut feedback = data.get_temp::<BtScanFeedbackVisit>(key)?;
        if feedback.scope != scope || Some(feedback.visit) != visit {
            data.remove::<BtScanFeedbackVisit>(key);
            return None;
        }
        match feedback.state {
            BtScanStartFeedback::Awaiting(ref expected)
                if worker.is_some_and(|current| expected.as_ptr() == std::sync::Arc::as_ptr(current)) =>
            {
                let Some(bluez_manager::DiscoveryStatus::Terminal(outcome)) = status else { return None; };
                if let Some(reason) = BtScanStartFailure::from_outcome(outcome) {
                    feedback.state = BtScanStartFeedback::Failed { reason, observed_at: now };
                    data.insert_temp(key, feedback);
                    return Some((reason, BT_SCAN_START_FEEDBACK_TTL));
                }
            }
            BtScanStartFeedback::Failed { reason, observed_at } if worker.is_none() => {
                if let Some(left) = now.checked_duration_since(observed_at)
                    .and_then(|age| BT_SCAN_START_FEEDBACK_TTL.checked_sub(age)).filter(|left| !left.is_zero()) {
                    return Some((reason, left));
                }
            }
            _ => {}
        }
        data.remove::<BtScanFeedbackVisit>(key);
        None
    })
}

fn bt_scan_failure_row(state: BluetoothListState, reason: Option<BtScanStartFailure>,
    lang: i18n::Lang) -> Option<Row>
{
    // The independent probe may still be checking after the worker exits.
    // Keep that Unknown status, but do not outrank known permission, block,
    // power or service failures.
    if state.recovery_only() && state != BluetoothListState::Unknown { return None; }
    Some(Row::Info { label: i18n::tr_for_language(lang, "Scan for devices").into(), value: reason?.text(lang).into() })
}

fn push_bt_list_and_scan_feedback(out: &mut Vec<Row>, state: BluetoothListState,
    detached: Option<Row>, failure: Option<Row>) {
    if let Some(row) = failure {
        out.push(row);
        // A current failed search is not a successful empty search. Keep
        // independent pair/connect feedback and never add an action for this.
        if matches!(state, BluetoothListState::Filtered | BluetoothListState::EmptyPaired | BluetoothListState::EmptyAll) {
            out.extend(detached);
            return;
        }
    }
    push_bt_list_feedback(out, state, detached);
}

fn scan_notice(outcome: bluez_manager::DiscoveryOutcome) -> Option<String> {
    use bluez_manager::DiscoveryOutcome::*;
    let detail = match outcome {
        Ended => return Some(t!("Bluetooth scan ended").into()),
        Cancelled => return None,
        Blocked => t!("Bluetooth adapter is blocked"),
        Unavailable => t!("Bluetooth unavailable"),
        StartTimedOut | TimedOut => t!("Bluetooth scan timed out"),
        StartRejected => steam_system_text("Bluetooth scan could not start.",
            "Impossible de lancer la recherche Bluetooth.", "No se pudo iniciar la búsqueda Bluetooth.",
            "Не удалось запустить поиск Bluetooth.", "无法开始蓝牙扫描。"),
        AdapterChanged => steam_system_text("Bluetooth adapter changed during the scan.",
            "L’adaptateur Bluetooth a changé pendant la recherche.", "El adaptador Bluetooth cambió durante la búsqueda.",
            "Адаптер Bluetooth изменился во время поиска.", "蓝牙适配器在扫描过程中发生了变化。"),
        StopUnconfirmed => steam_system_text("Could not confirm that the Bluetooth scan stopped.",
            "Impossible de confirmer l’arrêt de la recherche Bluetooth.", "No se pudo confirmar que la búsqueda Bluetooth se detuviera.",
            "Не удалось подтвердить остановку поиска Bluetooth.", "未能确认蓝牙扫描已停止。"),
    };
    Some(format!("{}: {detail}", t!("Action failed")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BtRowAction { Disconnect, Connect, PairAndConnect }

impl BtRowAction {
    fn for_device(paired: bool, connected: bool) -> Self {
        if connected { Self::Disconnect } else if paired { Self::Connect } else { Self::PairAndConnect }
    }
    fn label(self, battery: Option<u8>) -> String {
        let title = match self {
            Self::Disconnect => t!("Disconnect"),
            Self::Connect => t!("Connect"),
            Self::PairAndConnect => t!("Pair & Connect"),
        };
        match battery.filter(|_| self != Self::PairAndConnect) {
            Some(b) => format!("{title} · {b}%"),
            None => title.to_string(),
        }
    }
    fn commands(self, mac: &str) -> Result<Vec<bluez_manager::ArgvCommand>, bluez_manager::BluezError> {
        match self {
            Self::Disconnect => bluez_manager::build_disconnect_cmd(mac).map(|c| vec![c]),
            Self::Connect => bluez_manager::build_connect_cmd(mac).map(|c| vec![c]),
            Self::PairAndConnect => bluez_manager::build_pair_and_connect_cmds(mac),
        }
    }
    fn needs_pair_session(self) -> bool { self == Self::PairAndConnect }
}

#[test]
fn w25_bluetooth_connected_wins_over_pairing_for_all_four_flags() {
    use BtRowAction::*;
    for (paired, connected, expected, label, commands) in [
        (false, false, PairAndConnect, t!("Pair & Connect"), vec!["pair", "connect"]),
        (true, false, Connect, t!("Connect"), vec!["connect"]),
        (false, true, Disconnect, t!("Disconnect"), vec!["disconnect"]),
        (true, true, Disconnect, t!("Disconnect"), vec!["disconnect"]),
    ] {
        let mode = BtRowAction::for_device(paired, connected);
        assert_eq!(mode, expected);
        assert_eq!(mode.label(None), label);
        assert_eq!(mode.needs_pair_session(), !paired && !connected);
        assert_eq!(mode.label(Some(40)), if mode.needs_pair_session() { label.to_string() }
            else { format!("{label} · 40%") });
        let argv = mode.commands("aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(argv.iter().map(|cmd| cmd.args[0].as_str()).collect::<Vec<_>>(), commands);
        assert!(argv.iter().all(|cmd| cmd.program == "bluetoothctl" && cmd.args[1] == "AA:BB:CC:DD:EE:FF"));
        assert!(mode.commands("invalid").is_err());
    }
}

const BT_FORGET_TTL: Duration = Duration::from_secs(6);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BtRowTicket {
    observed_at: Instant,
    target: bluez_manager::BtDeviceWitness,
    controller: Option<(u32, String)>,
    mode: BtRowAction,
}

fn bt_controller(rfkill: &[bluez_manager::RfkillEntry]) -> Option<Option<(u32, String)>> {
    let row = bluez_manager::find_bluetooth_rfkill(rfkill);
    // Reject ambiguous/unverified hci0 entries rather than silently falling
    // back to the default controller when it was explicitly observed.
    if row.is_none() && rfkill.iter().any(|r| r.index == 0 || r.name == bluez_manager::DEFAULT_ADAPTER) {
        return None;
    }
    if row.is_some_and(|r| r.hard_blocked || r.soft_blocked) { return None; }
    Some(row.map(|r| (r.index, r.name.clone())))
}

impl BtRowTicket {
    fn capture(snap: &BluetoothProbeSnapshot, mac: &str, at: Instant) -> Option<Self> {
        if !snap.available || !snap.adapter.powered || bt_radio_blocked(snap)
            || snap.sampled_at != Some(at) { return None; }
        let mac = bluez_manager::normalize_mac(mac).ok()?;
        let mut devices = snap.devices.iter().filter(|d| d.mac.eq_ignore_ascii_case(&mac));
        let dev = devices.next()?;
        let mut witnesses = snap.witnesses.iter().filter(|d| d.mac == mac);
        let target = witnesses.next()?;
        let controller = bt_controller(&snap.rfkill)?;
        let adapter = controller.as_ref().map_or(bluez_manager::DEFAULT_ADAPTER, |(_, s)| s.as_str());
        if devices.next().is_some() || witnesses.next().is_some()
            || target.adapter != adapter || target.paired != dev.paired || target.connected != dev.connected {
            return None;
        }
        Some(Self { observed_at: at, target: target.clone(), controller,
            mode: BtRowAction::for_device(dev.paired, dev.connected) })
    }

    fn same_state(&self, other: &Self) -> bool {
        self.target == other.target && self.controller == other.controller && self.mode == other.mode
    }

    fn fresh(&self, now: Instant, ttl: Duration) -> bool {
        now.checked_duration_since(self.observed_at).is_some_and(|age| age <= ttl)
    }

    fn matches(&self, cache: Option<&(Instant, BluetoothProbeSnapshot)>, now: Instant, ttl: Duration) -> bool {
        self.fresh(now, ttl) && cache.and_then(|(at, snap)| Self::capture(snap, &self.target.mac, *at))
            .as_ref() == Some(self)
    }

    fn key(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut hash);
        format!("bt-dev-{}-{:016x}", self.target.mac, hash.finish())
    }

    fn id(&self) -> Id { Id::unique(("bp-set-row", BLUETOOTH, self.key().as_str())) }
}

// Presentation identity is deliberately separate from a device ticket. A
// number is only a stable hint during this exact visit; it neither identifies
// a physical device outside the observation nor grants any write permission.
#[derive(Clone, Debug)]
pub(super) struct BtIdentityPresentation {
    ticket: BtRowTicket,
    ordinal: u64,
    marked: bool,
}
impl BtIdentityPresentation {
    fn marker(&self) -> Option<String> { self.marked.then(|| format!("#{}", self.ordinal)) }
}

#[derive(Clone)]
struct BtIdentityRoster {
    scope: RadioSettingsVisit,
    visit: u64,
    next: u64,
    visible: Vec<BtIdentityPresentation>,
}
impl BtIdentityRoster {
    fn new(scope: RadioSettingsVisit, visit: u64) -> Self {
        Self { scope, visit, next: 1, visible: Vec::new() }
    }

    fn reconcile(&mut self, snap: &BluetoothProbeSnapshot, at: Instant) -> Vec<BtIdentityPresentation> {
        let mut candidates: Vec<_> = snap.devices.iter().filter_map(|dev|
            BtRowTicket::capture(snap, &dev.mac, at).map(|ticket| (ticket, bt_needs_identity_marker(snap, dev))))
            .collect();
        // The initial numbering is deterministic, then the exact same object
        // retains its number through reorder, RSSI, battery and group changes.
        candidates.sort_by(|(a, _), (b, _)| {
            let a = &a.target; let b = &b.target;
            (&a.owner, &a.adapter, &a.adapter_address, &a.path, &a.address_type, &a.mac)
                .cmp(&(&b.owner, &b.adapter, &b.adapter_address, &b.path, &b.address_type, &b.mac))
        });
        let previous = std::mem::take(&mut self.visible);
        for (ticket, marked) in candidates {
            let old = previous.iter().find(|entry| entry.ticket.controller == ticket.controller
                && entry.ticket.target.same_object(&ticket.target));
            let ordinal = if let Some(entry) = old { entry.ordinal } else {
                let Some(next) = self.next.checked_add(1) else { continue; };
                let ordinal = self.next;
                self.next = next;
                ordinal
            };
            self.visible.push(BtIdentityPresentation {
                ticket, ordinal, marked: marked || old.is_some_and(|entry| entry.marked),
            });
        }
        // A disappeared or unverifiable object has no current label; a later
        // replacement must earn a new number, even if its name/MAC matches.
        self.visible.clone()
    }
}

fn bt_display_name(dev: &bluez_manager::BluetoothDeviceInfo) -> String {
    let name: String = dev.name.chars().filter(|ch| !ch.is_control()).collect();
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(&dev.mac) || bluez_manager::normalize_mac(name).is_ok() {
        steam_system_text("Bluetooth device", "Appareil Bluetooth", "Dispositivo Bluetooth",
            "Устройство Bluetooth", "蓝牙设备").to_owned()
    } else { name.to_owned() }
}
fn bt_needs_identity_marker(snap: &BluetoothProbeSnapshot, dev: &bluez_manager::BluetoothDeviceInfo) -> bool {
    let raw: String = dev.name.chars().filter(|ch| !ch.is_control()).collect();
    let raw = raw.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case(&dev.mac) || bluez_manager::normalize_mac(raw).is_ok() {
        return true;
    }
    let name = bt_display_name(dev).to_lowercase();
    snap.devices.iter().filter(|other| bt_display_name(other).to_lowercase() == name).count() > 1
}
fn bt_identity_entry<'a>(snap: &'a BluetoothProbeSnapshot, dev: &bluez_manager::BluetoothDeviceInfo,
    ticket: &BtRowTicket) -> Option<Option<&'a BtIdentityPresentation>> {
    let mut matches = snap.presented_identities.iter().filter(|entry| entry.ticket == *ticket);
    if let Some(entry) = matches.next() {
        if matches.next().is_some() { return None; }
        if bt_needs_identity_marker(snap, dev) && !entry.marked { return None; }
        return Some(Some(entry));
    }
    // A unique, named row is the existing presentation, not an invented
    // number. Ambiguous or nameless rows without a real witness are inert.
    (!bt_needs_identity_marker(snap, dev)).then_some(None)
}
fn bt_identity_marker(snap: &BluetoothProbeSnapshot, dev: &bluez_manager::BluetoothDeviceInfo,
    ticket: &BtRowTicket) -> Option<Option<String>> {
    Some(bt_identity_entry(snap, dev, ticket)?.and_then(BtIdentityPresentation::marker))
}
// Keep the terminal fallback and the actual interactive device row on
// the same identity gate. A raw Device1 or a status-only row is not enough.
fn bt_interactive_row(snap: &BluetoothProbeSnapshot, dev: &bluez_manager::BluetoothDeviceInfo,
    sampled: Instant) -> Option<(BtRowTicket, Option<String>)> {
    let ticket = BtRowTicket::capture(snap, &dev.mac, sampled)?;
    let marker = bt_identity_marker(snap, dev, &ticket)?;
    Some((ticket, marker))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
pub(in crate::bigpicture) struct QamPairedDevice {
    pub(in crate::bigpicture) face: crate::bigpicture::steam_ui::qam::quick_settings::QuickBtDevice,
    ticket: BtRowTicket,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamPairedDevice {
    fn project(snap: &BluetoothProbeSnapshot, at: Instant, now: Instant, owner: Id,
        roster: &mut BtIdentityRoster) -> Vec<Self> {
        use crate::bigpicture::steam_ui::qam::quick_settings::QuickBtDevice;
        if snap.failure.is_some() || !now.checked_duration_since(at).is_some_and(|age| age < BT_FORGET_TTL) {
            return Vec::new();
        }
        let entries = roster.reconcile(snap, at);
        snap.devices.iter().filter(|dev| dev.paired).filter_map(|dev| {
            let ticket = BtRowTicket::capture(snap, &dev.mac, at)?;
            let w = &ticket.target;
            if w.owner.is_empty() || w.adapter_address.is_empty() || w.address_type.is_empty()
                || w.path != format!("/org/bluez/{}/dev_{}", w.adapter, w.mac.replace(':', "_"))
                || snap.witnesses.iter().filter(|other| other.path == w.path).count() != 1 { return None; }
            let entry = entries.iter().find(|entry| entry.ticket == ticket)?;
            let id = Id::new(("native-qam-paired-object", owner, &w.owner, &w.adapter, &w.adapter_address,
                &w.path, &w.mac, &w.address_type, &ticket.controller));
            let name = bt_labelled_name(&bt_display_name(dev), entry.marker().as_deref());
            let state = if dev.connected { t!("Connected") } else { t!("Disconnected") };
            // The existing native QAM quick worker may connect, but not disconnect.
            // Disconnect must go to its real Settings owner for a separate new input.
            let action = ticket.mode.label(dev.battery_pct.filter(|v| *v <= 100));
            let action = if dev.connected { format!("{} > {action}", t!("Settings")) } else { action };
            let label = format!("{name} · {} · {action}", bt_typed_status(state.to_owned(), dev.kind));
            Some(Self { face: QuickBtDevice { id, publication: id.with(&ticket), label,
                icon: bt_device_icon(dev.kind) }, ticket })
        }).collect()
    }

    pub(in crate::bigpicture) fn current(&self, settings: &SettingsState, now: Instant) -> bool {
        settings.bt_scan.is_none() && settings.bt_pair_modal.is_none() && settings.bt_forget_confirm.is_none()
            && settings.bt_pair_session.as_ref().is_none_or(|session| !session.active())
            && now.checked_duration_since(self.ticket.observed_at).is_some_and(|age| age < BT_FORGET_TTL)
            && self.ticket.matches(settings.bt_cache.as_ref(), now, BT_FORGET_TTL)
    }
    pub(in crate::bigpicture) fn connected(&self) -> bool { self.ticket.target.connected }
    pub(in crate::bigpicture) fn connect_target(&self) -> (bluez_manager::BtDeviceWitness, Instant) {
        (self.ticket.target.clone(), self.ticket.observed_at)
    }
    pub(in crate::bigpicture) fn handoff(&self, bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
        if self.current(&bp.settings, Instant::now()) && !bp.in_game() && !bp.pin_modal_open()
            && !bp.is_lock_screen_active() && radio_settings_action(bp, f, ctx, BLUETOOTH,
                RadioSettingsVisit::current(bp, f, ctx)) {
            // Focus only. Never carry QAM's A/Release into a Settings action.
            let id = self.ticket.id();
            restore_modal_origin(bp, id);
            let _ = bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.settings.rows_paused = Some(id);
            bp.settings.bluetooth_transition_focus = Some((id, None));
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(in crate::bigpicture) fn qam_paired_devices(settings: &mut SettingsState, f: &Frame, ctx: &egui::Context,
    scope: RadioSettingsVisit, owner: Id) -> Vec<QamPairedDevice> {
    let now = Instant::now();
    if settings.bt_scan.is_some() || settings.bt_pair_modal.is_some() || settings.bt_forget_confirm.is_some()
        || settings.bt_pair_session.as_ref().is_some_and(|s| s.active()) { return Vec::new(); }
    let _ = drain_bluetooth_probe(settings, Instant::now);
    // A read-only, bounded inventory sample, never discovery or an automatic connection.
    if settings.bt_rx.is_none() && settings.bt_cache.as_ref().is_none_or(|(at, _)|
        now.checked_duration_since(*at).is_none_or(|age| age >= BT_FORGET_TTL)) {
        settings.bt_rx = Some(start_bluetooth_probe(f, ctx.clone()));
    }
    let Some((at, snap)) = &settings.bt_cache else { return Vec::new(); };
    if let Some(age) = now.checked_duration_since(*at).filter(|age| *age < BT_FORGET_TTL) {
        ctx.request_repaint_after(BT_FORGET_TTL - age);
    }
    let key = Id::new(("native-qam-paired-labels", ctx.viewport_id()));
    ctx.data_mut(|d| {
        let (_, mut roster) = d.get_temp::<(Id, BtIdentityRoster)>(key)
            .filter(|(prior, _)| *prior == owner).unwrap_or_else(|| (owner, BtIdentityRoster::new(scope, 1)));
        let out = QamPairedDevice::project(snap, *at, now, owner, &mut roster);
        d.insert_temp(key, (owner, roster));
        out
    })
}

fn bt_labelled_name(name: &str, marker: Option<&str>) -> String {
    marker.map_or_else(|| name.to_owned(), |marker| format!("{marker} · {name}"))
}
fn observe_bt_identities(ctx: &egui::Context, scope: RadioSettingsVisit, visit: Option<u64>,
    snap: &BluetoothProbeSnapshot, at: Option<Instant>) -> Vec<BtIdentityPresentation> {
    let key = Id::unique(("bp-bt-identity-roster", ctx.viewport_id()));
    ctx.data_mut(|data| {
        let Some(visit) = visit else { data.remove::<BtIdentityRoster>(key); return Vec::new(); };
        // Edit the exact temporary roster in this one data lock. A Default
        // placeholder would have no proven scope or visit.
        let roster = data.get_temp_mut_or_insert_with(key, || BtIdentityRoster::new(scope, visit));
        if roster.scope != scope || roster.visit != visit {
            *roster = BtIdentityRoster::new(scope, visit);
        }
        // A refresh in flight cannot display or authorize a prior sample.
        // Keep numbering until a real new sample reports which objects survived.
        at.map_or_else(Vec::new, |sample| roster.reconcile(snap, sample))
    })
}

fn drain_bluetooth_probe(
    settings: &mut SettingsState, received_at: impl FnOnce() -> Instant,
) -> Option<Instant> {
    let rx = settings.bt_rx.as_ref()?;
    match rx.try_recv() {
        Ok(snap) => {
            settings.bt_rx = None;
            // The worker can sample and publish after the frame took its clock.
            // Validate against receipt time, but never age the cache from it.
            let now = received_at();
            if let Some(at) = snap.sampled_at.filter(|at| *at <= now
                && settings.bt_cache.as_ref().is_none_or(|(previous, _)| *at > *previous)) {
                settings.bt_cache = Some((at, snap));
                return Some(now);
            }
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => { settings.bt_rx = None; }
        Err(std::sync::mpsc::TryRecvError::Empty) => {}
    }
    None
}

#[cfg(test)]
mod w34_bt_row_ticket_tests {
    use super::*;

    fn sample(at: Instant) -> BluetoothProbeSnapshot {
        let mac = "02:00:00:00:00:01";
        BluetoothProbeSnapshot {
            adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
            devices: vec![bluez_manager::BluetoothDeviceInfo { mac: mac.into(), name: "Fixture".into(),
                kind: bluez_manager::BluetoothDeviceKind::Generic, paired: true, connected: false, rssi: None, battery_pct: Some(50) }],
            available: true, sampled_at: Some(at),
            witnesses: vec![bluez_manager::BtDeviceWitness {
                owner: ":1.2".into(), adapter: "hci0".into(), adapter_address: "02:00:00:00:00:02".into(),
                path: "/org/bluez/hci0/dev_02_00_00_00_00_01".into(), mac: mac.into(),
                address_type: "public".into(), paired: true, connected: false,
            }],
            ..Default::default()
        }
    }


    #[test]
    fn w53_qam_paired_rows_bind_duplicate_labels_to_disjoint_objects_and_samples() {
        let now = Instant::now();
        let owner = Id::new("synthetic-QAM");
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let mut roster = BtIdentityRoster::new(scope, 1);
        let mut snap = sample(now);
        let mut second = snap.devices[0].clone();
        second.mac = "02:00:00:00:00:02".into(); second.connected = true;
        second.battery_pct = Some(74); second.kind = bluez_manager::BluetoothDeviceKind::Audio;
        let mut witness = snap.witnesses[0].clone();
        witness.mac = second.mac.clone(); witness.connected = true;
        witness.path = "/org/bluez/hci0/dev_02_00_00_00_00_02".into();
        snap.devices.push(second); snap.witnesses.push(witness);
        let rows = QamPairedDevice::project(&snap, now, now, owner, &mut roster);
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].face.id, rows[1].face.id);
        assert!(rows[0].face.label.contains(t!("Connect")) && !rows[0].connected());
        assert!(rows[1].face.label.contains(t!("Disconnect")) && rows[1].face.label.contains("74%"));
        assert!(rows[1].face.label.contains(t!("Settings")) && rows[1].connected());
        let later = now + Duration::from_millis(10); snap.sampled_at = Some(later);
        snap.devices.reverse();
        let fresh = QamPairedDevice::project(&snap, later, later, owner, &mut roster);
        assert_eq!(fresh[0].face.id, rows[1].face.id);
        assert_ne!(fresh[0].face.publication, rows[1].face.publication);
        assert!(!rows[1].ticket.matches(Some(&(later, snap.clone())), later, BT_FORGET_TTL));
        let other = QamPairedDevice::project(&snap, later, later, owner.with("new visit"), &mut roster);
        assert_ne!(other[0].face.id, fresh[0].face.id);
        snap.witnesses[1].adapter_address = "02:00:00:00:00:FF".into();
        let replaced = QamPairedDevice::project(&snap, later, later, owner, &mut roster);
        assert_ne!(replaced[0].face.id, fresh[0].face.id);
        assert!(QamPairedDevice::project(&snap, later, later + BT_FORGET_TTL, owner, &mut roster).is_empty());
        snap.adapter.powered = false;
        assert!(QamPairedDevice::project(&snap, later, later, owner, &mut roster).is_empty());
    }

    // Fake BlueZ publications exercise the actual grouping and ticket capture.
    fn w52_focus_snapshot(at: Instant, paired: bool, connected: bool) -> BluetoothProbeSnapshot {
        let mut snap = sample(at);
        snap.devices[0].name = "Synthetic identical device name".repeat(12);
        snap.devices[0].paired = paired;
        snap.devices[0].connected = connected;
        snap.witnesses[0].paired = paired;
        snap.witnesses[0].connected = connected;
        let mut other = snap.devices[0].clone();
        other.mac = "02:00:00:00:00:03".into();
        other.paired = false;
        other.connected = false;
        let mut other_witness = snap.witnesses[0].clone();
        other_witness.mac = other.mac.clone();
        other_witness.path = "/org/bluez/hci0/dev_02_00_00_00_00_03".into();
        other_witness.paired = false;
        other_witness.connected = false;
        snap.devices.push(other);
        snap.witnesses.push(other_witness);
        snap
    }

    #[test]
    fn w52_bt_identity_roster_is_exact_stable_and_non_reusable() {
        let at = Instant::now();
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let mut roster = BtIdentityRoster::new(scope, 9);
        let mut initial = w52_focus_snapshot(at, false, false);
        let mac = initial.devices[0].mac.clone();
        let sibling = initial.devices[1].mac.clone();
        let marker = |snap: &BluetoothProbeSnapshot, mac: &str| {
            let dev = snap.devices.iter().find(|dev| dev.mac == mac).unwrap();
            let ticket = BtRowTicket::capture(snap, mac, snap.sampled_at.unwrap()).unwrap();
            bt_identity_marker(snap, dev, &ticket).flatten()
        };
        initial.presented_identities = roster.reconcile(&initial, at);
        let first = marker(&initial, &mac).unwrap();
        let second = marker(&initial, &sibling).unwrap();
        assert_ne!(first, second);
        assert!(!first.contains(&mac));
        let later = at + Duration::from_millis(1);
        let mut reordered = w52_focus_snapshot(later, true, true);
        reordered.devices.reverse();
        reordered.witnesses.reverse();
        reordered.presented_identities = roster.reconcile(&reordered, later);
        assert_eq!(marker(&reordered, &mac).as_ref(), Some(&first));
        assert_eq!(marker(&reordered, &sibling).as_ref(), Some(&second));

        let next = later + Duration::from_millis(1);
        reordered.sampled_at = Some(next);
        reordered.devices.retain(|dev| dev.mac == sibling);
        reordered.witnesses.retain(|w| w.mac == sibling);
        reordered.presented_identities = roster.reconcile(&reordered, next);
        assert_eq!(marker(&reordered, &sibling).as_ref(), Some(&second)); // still marked
        let last = next + Duration::from_millis(1);
        let mut replacement = w52_focus_snapshot(last, true, false);
        replacement.witnesses[0].address_type = "random".into();
        replacement.presented_identities = roster.reconcile(&replacement, last);
        let third = marker(&replacement, &mac).unwrap();
        assert_ne!(third, first);
        assert_ne!(third, second);
        assert_eq!(marker(&replacement, &sibling).as_ref(), Some(&second));

        replacement.devices[0].name = mac.clone();
        assert!(!bt_display_name(&replacement.devices[0]).contains(&mac));
        replacement.presented_identities.clear();
        let ticket = BtRowTicket::capture(&replacement, &mac, last).unwrap();
        assert!(bt_identity_marker(&replacement, &replacement.devices[0], &ticket).is_none());
        replacement.witnesses.clear();
        assert!(roster.reconcile(&replacement, last).is_empty());
        let ctx = egui::Context::default();
        let fresh = w52_focus_snapshot(at, false, false);
        assert_eq!(observe_bt_identities(&ctx, scope, Some(9), &fresh, Some(at)).len(), 2);
        assert!(observe_bt_identities(&ctx, scope, None, &fresh, Some(at)).is_empty());
        assert_eq!(observe_bt_identities(&ctx, scope, Some(10), &fresh, Some(at)).len(), 2);
    }

    #[test]
    fn w53_bt_elided_names_get_current_visit_ordinals_on_action_and_forget_rows() {
        let at = Instant::now();
        let mut bp = BigPicture::default();
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let mut roster = BtIdentityRoster::new(scope, 9);
        let mut snap = w52_focus_snapshot(at, true, false);
        for (i, (dev, witness)) in snap.devices.iter_mut().zip(&mut snap.witnesses).enumerate() {
            dev.name = format!("{}{}", "W".repeat(100), if i == 0 { "A" } else { "B" });
            dev.paired = true;
            witness.paired = true;
        }
        let macs = [snap.devices[0].mac.clone(), snap.devices[1].mac.clone()];
        let read = |bp: &BigPicture, snap: &BluetoothProbeSnapshot, mac: &str, now: Instant| {
            let ticket = BtRowTicket::capture(snap, mac, now).unwrap();
            let key = ticket.key();
            let device = bluetooth_button_presentation(bp, &key, now).unwrap();
            let forget = bluetooth_button_presentation(bp, &format!("bt-forget-{key}"), now).unwrap();
            assert_eq!(device.identity, forget.identity);
            assert!(!device.mark_full_name && !forget.mark_full_name);
            let ordinal = device.identity.unwrap();
            assert!(!ordinal.contains(mac));
            (key, ordinal)
        };
        snap.presented_identities = roster.reconcile(&snap, at);
        bp.settings.bt_cache = Some((at, snap.clone()));
        let a = read(&bp, &snap, &macs[0], at);
        let b = read(&bp, &snap, &macs[1], at);
        assert_ne!(a.1, b.1);

        let next = at + Duration::from_millis(10);
        snap.sampled_at = Some(next);
        snap.devices.reverse();
        snap.witnesses.reverse();
        snap.devices[0].rssi = Some(-38);
        snap.devices[1].rssi = Some(-81);
        snap.presented_identities = roster.reconcile(&snap, next);
        bp.settings.bt_cache = Some((next, snap.clone()));
        assert_eq!(read(&bp, &snap, &macs[0], next).1, a.1);
        assert_eq!(read(&bp, &snap, &macs[1], next).1, b.1);
        assert!(bluetooth_button_presentation(&bp, &a.0, next).is_none());
        let old = read(&bp, &snap, &macs[1], next).0;

        let last = next + Duration::from_millis(10);
        snap.sampled_at = Some(last);
        snap.witnesses[0].owner = ":1.99".into();
        snap.presented_identities = roster.reconcile(&snap, last);
        bp.settings.bt_cache = Some((last, snap.clone()));
        assert_ne!(read(&bp, &snap, &macs[1], last).1, b.1);
        assert!(bluetooth_button_presentation(&bp, &old, last).is_none());
        snap.devices[0].name = snap.devices[1].name.clone();
        snap.presented_identities = roster.reconcile(&snap, last);
        bp.settings.bt_cache = Some((last, snap.clone()));
        for dev in &snap.devices {
            let key = BtRowTicket::capture(&snap, &dev.mac, last).unwrap().key();
            assert!(bluetooth_button_presentation(&bp, &key, last).unwrap().mark_full_name);
        }
    }

    #[test]
    fn w52_bt_identity_context_keeps_same_visit_and_retires_in_place() {
        let ctx = egui::Context::default();
        let key = Id::unique(("bp-bt-identity-roster", ctx.viewport_id()));
        let at = Instant::now();
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let fresh = w52_focus_snapshot(at, false, false);
        let mac = &fresh.devices[0].mac;
        let sibling = &fresh.devices[1].mac;
        let ordinal = |rows: &[BtIdentityPresentation], mac: &str| {
            rows.iter().find(|row| row.ticket.target.mac == mac).unwrap().ordinal
        };
        let initial = observe_bt_identities(&ctx, scope, Some(9), &fresh, Some(at));
        let first = ordinal(&initial, mac);
        let second = ordinal(&initial, sibling);
        assert_ne!(first, second);
        assert!(observe_bt_identities(&ctx, scope, Some(9), &fresh, None).is_empty());
        let before = ctx.data(|data| data.get_temp::<BtIdentityRoster>(key)).unwrap();
        assert_eq!(ordinal(&before.visible, mac), first);

        let later = at + Duration::from_millis(1);
        let mut remaining = w52_focus_snapshot(later, false, false);
        remaining.devices.retain(|d| d.mac == *sibling);
        remaining.witnesses.retain(|w| w.mac == *sibling);
        let rows = observe_bt_identities(&ctx, scope, Some(9), &remaining, Some(later));
        assert_eq!(rows.len(), 1);
        assert_eq!(ordinal(&rows, sibling), second);
        let returned_at = later + Duration::from_millis(1);
        let returned = w52_focus_snapshot(returned_at, false, false);
        let rows = observe_bt_identities(&ctx, scope, Some(9), &returned, Some(returned_at));
        assert!(ordinal(&rows, mac) > first.max(second));
        assert_eq!(ordinal(&rows, sibling), second);

        // Same visible names and visit number are not scope authority.
        let other = RadioSettingsVisit { owner: Some(6), ..scope };
        assert!(observe_bt_identities(&ctx, other, Some(9), &returned, None).is_empty());
        let reset = ctx.data(|data| data.get_temp::<BtIdentityRoster>(key)).unwrap();
        assert_eq!(reset.scope, other);
        assert!(reset.visible.is_empty());
        assert_eq!(reset.next, 1);

        assert!(observe_bt_identities(&ctx, other, None, &returned, Some(returned_at)).is_empty());
        assert!(ctx.data(|data| data.get_temp::<BtIdentityRoster>(key)).is_none());
        let rows = observe_bt_identities(&ctx, other, Some(10), &returned, Some(returned_at));
        assert_eq!(ordinal(&rows, mac), first);
        assert_eq!(ordinal(&rows, sibling), second);
        let next_visit = ctx.data(|data| data.get_temp::<BtIdentityRoster>(key)).unwrap();
        assert_eq!(next_visit.visit, 10);
        assert!(observe_bt_identities(&ctx, other, Some(11), &returned, None).is_empty());
        let next_visit = ctx.data(|data| data.get_temp::<BtIdentityRoster>(key)).unwrap();
        assert_eq!(next_visit.visit, 11);
        assert_eq!(next_visit.next, 1);
        assert!(next_visit.visible.is_empty());
    }

    #[test]
    fn w52_bt_native_terminal_is_bound_to_original_operation_and_visit() {
        use bluez_manager::BtNativeFailure as F;
        let at = Instant::now();
        let done = at + Duration::from_millis(1);
        let later = done + Duration::from_millis(1);
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let initial = w52_focus_snapshot(at, false, false);
        let mac = &initial.devices[0].mac;
        let ticket = BtRowTicket::capture(&initial, mac, at).unwrap();
        let mut fresh = w52_focus_snapshot(later, false, false);
        fresh.presented_identities = BtIdentityRoster::new(scope, 9).reconcile(&fresh, later);
        let curr = BtRowTicket::capture(&fresh, mac, later).unwrap();
        let mut labels = std::collections::BTreeSet::new();
        for (reason, display) in [
            (F::Rejected, BtDeviceDisplay::Rejected), (F::Cancelled, BtDeviceDisplay::Cancelled),
            (F::PromptExpired, BtDeviceDisplay::PromptExpired), (F::PermissionDenied, BtDeviceDisplay::PermissionDenied),
            (F::TimedOut, BtDeviceDisplay::TimedOut), (F::TargetChanged, BtDeviceDisplay::TargetChanged),
        ] {
            let attempt = BtDeviceAttempt::new(scope, 9, ticket.clone()).unwrap();
            attempt.finish(attempt.operation + 1, done, BtDeviceOutcome::Succeeded);
            assert_eq!(attempt.phase(), BtDevicePhase::Requested);
            attempt.finish(attempt.operation, done, BtDeviceOutcome::from_failure(reason));
            attempt.finish(attempt.operation, later, BtDeviceOutcome::Succeeded);
            assert_eq!(attempt.matching_display(scope, 9, later, BT_FORGET_TTL, &ticket), Some(BtDeviceDisplay::AwaitingReadback));
            assert_eq!(attempt.matching_display(scope, 9, later, BT_FORGET_TTL, &curr), Some(display));
            assert!(labels.insert(display.label()));
            assert!(attempt.matching_display(scope, 10, later, BT_FORGET_TTL, &curr).is_none());
            assert!(attempt.detached_display(scope, Some(9), &fresh, true, later, BT_FORGET_TTL).is_none());
            let mut gone = fresh.clone();
            gone.devices.remove(0); gone.witnesses.remove(0);
            assert_eq!(attempt.detached_display(scope, Some(9), &gone, true, later, BT_FORGET_TTL), Some(display));
            assert!(attempt.detached_display(scope, Some(10), &gone, true, later, BT_FORGET_TTL).is_none());
            assert!(attempt.detached_display(scope, None, &gone, true, later, BT_FORGET_TTL).is_none());
            assert!(attempt.detached_display(scope, Some(9), &initial, true, later, BT_FORGET_TTL).is_none());
        }
    }


    #[test]
    fn w53_bluetooth_pair_loss_feedback_follows_actual_renderable_row() {
        use bluez_manager::BtNativeFailure as F;
        let at = Instant::now();
        let done = at + Duration::from_millis(1);
        let sampled = done + Duration::from_millis(1);
        let expires = done + BT_DEVICE_FEEDBACK_TTL;
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let mut roster = BtIdentityRoster::new(scope, 9);
        let mut initial = w52_focus_snapshot(at, true, false);
        initial.presented_identities = roster.reconcile(&initial, at);
        let mac = initial.devices[0].mac.clone();
        let (origin, _) = bt_interactive_row(&initial, &initial.devices[0], at).unwrap();
        assert_eq!(origin.mode, BtRowAction::Connect);

        // Same Device1 object and displayed name, but no longer paired:
        // the effective default filter hides it without removing it from the probe.
        let mut lost = w52_focus_snapshot(sampled, false, false);
        lost.presented_identities = roster.reconcile(&lost, sampled);
        let (current, marker) = bt_interactive_row(&lost, &lost.devices[0], sampled).unwrap();
        assert!(origin.target.same_object(&current.target));
        assert!(!current.target.paired && !current.target.connected);
        assert!(marker.is_some()); // Identical names need the current real roster.
        assert_eq!(bluetooth_list_state(Some(&lost), false, None), BluetoothListState::Filtered);
        assert_eq!(bluetooth_list_state(Some(&lost), true, None), BluetoothListState::Visible);
        assert!(bt_grouped_devices(&lost.devices, false).into_iter().flatten().all(|d| d.mac != mac));
        assert!(bt_grouped_devices(&lost.devices, true).into_iter().flatten().any(|d| d.mac == mac));

        for (reason, expected) in [(F::TargetChanged, BtDeviceDisplay::TargetChanged),
            (F::Failed, BtDeviceDisplay::Failed)] {
            let attempt = BtDeviceAttempt::new(scope, 9, origin.clone()).unwrap();
            attempt.finish(attempt.operation, done, BtDeviceOutcome::from_failure(reason));
            let row = |snap, filter, now| {
                bt_detached_feedback_row(Some(attempt.as_ref()), scope, Some(9), snap, filter, now, BT_FORGET_TTL)
            };
            let assert_reason = |rendered| {
                assert!(matches!(rendered, Some(Row::Info { label, value })
                    if label == t!("Bluetooth devices") && value == expected.label()));
            };

            assert_reason(row(&lost, false, sampled));
            assert!(row(&lost, true, sampled).is_none()); // Inline owns the reason, no duplicate.
            assert_eq!(attempt.readout(scope, 9, sampled, BT_FORGET_TTL, &current).map(|r| r.display), Some(expected));

            // Visible but identity-inert is status-only, not an interactive
            // row that can carry the attempt's terminal reason.
            let mut no_identity = lost.clone();
            no_identity.presented_identities.clear();
            assert!(bt_interactive_row(&no_identity, &no_identity.devices[0], sampled).is_none());
            assert_reason(row(&no_identity, true, sampled));

            let mut other_visible = lost.clone();
            other_visible.devices[1].paired = true;
            other_visible.witnesses[1].paired = true;
            assert_eq!(bluetooth_list_state(Some(&other_visible), false, None), BluetoothListState::Visible);
            assert_reason(row(&other_visible, false, sampled));

            assert!(bt_detached_feedback_row(Some(attempt.as_ref()), scope, Some(10),
                &lost, false, sampled, BT_FORGET_TTL).is_none());
            assert!(row(&initial, false, sampled).is_none()); // Pre-terminal stale observation.
            let state = bluetooth_list_state(Some(&lost), false, None);
            let mut during = Vec::new();
            push_bt_list_feedback(&mut during, state, row(&lost, false, expires - Duration::from_millis(1)));
            assert_eq!(during.len(), 1);
            assert_reason(during.pop());
            assert!(row(&lost, false, expires).is_none());
            let mut normal = Vec::new();
            push_bt_list_feedback(&mut normal, state, row(&lost, false, expires));
            assert!(matches!(&normal[..], [Row::Info { label, value }]
                if label == bluetooth_status_label()
                    && Some(value.as_str()) == bluetooth_empty_text(BluetoothListState::Filtered)));
        }
    }

    #[test]
    fn w52_bluetooth_discovery_dropout_returns_only_original_device_and_no_old_press() {
        let at = Instant::now();
        let missing_at = at + Duration::from_millis(1);
        let back_at = missing_at + Duration::from_millis(1);
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let initial = w52_focus_snapshot(at, false, false);
        let mac = &initial.devices[0].mac;
        let old = BtRowTicket::capture(&initial, mac, at).unwrap();
        let mut missing = w52_focus_snapshot(missing_at, false, false);
        missing.devices.remove(0);
        missing.witnesses.remove(0);
        assert_eq!(missing.devices[0].name, initial.devices[0].name);
        let mut back = w52_focus_snapshot(back_at, true, true);
        back.devices.reverse();
        back.witnesses.reverse();
        let new = BtRowTicket::capture(&back, mac, back_at).unwrap();

        for press_on_refresh in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(BLUETOOTH, 0.0);
            bp.focus.current = Some(old.id());
            bp.settings.last_focus = Some(old.id());
            let refresh = bt_forget_refresh_origin();
            let mut submit = |snapshot: &BluetoothProbeSnapshot, now, press| {
                let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, press);
                    publish_bluetooth_discovery_rows(&mut bp, ui.ctx(),
                        w52_focus_visit(snapshot, scope), false, Some(snapshot), now);
                });
                textures.finish(&mut out);
                (bp.focus.current, bp.focus.controller_press_on(new.id()))
            };
            assert_eq!(submit(&initial, at, false).0, Some(old.id()));
            assert_eq!(submit(&missing, missing_at, false).0, Some(refresh));
            assert_eq!(submit(&missing, missing_at + Duration::from_micros(1), false).0, Some(refresh));
            assert_eq!(submit(&back, back_at, press_on_refresh),
                (Some(if press_on_refresh { refresh } else { new.id() }), false));
        }
    }

    #[test]
    fn w52_bluetooth_discovery_dropout_retires_on_replacement_expiry_and_pair_retirement() {
        let at = Instant::now();
        let absent_at = at + Duration::from_millis(2);
        let old_snap = w52_focus_snapshot(at, false, false);
        let mac = old_snap.devices[0].mac.clone();
        let ticket = BtRowTicket::capture(&old_snap, &mac, at).unwrap();
        let row = BtPresentedRow::Device(ticket);
        let start = BtParkedFocus::Row(row.clone());
        let mut absent = w52_focus_snapshot(absent_at, false, false);
        absent.devices.remove(0);
        absent.witnesses.remove(0);
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let returned = |sampled| w52_focus_visit(&w52_focus_snapshot(sampled, false, false), scope).rows;
        let park = start.continue_discovery(&absent, absent_at).unwrap();
        // A stale publication predating the first gap cannot silently rebind.
        assert!(park.resume(&returned(at + Duration::from_millis(1)), absent_at).is_none());
        let later = absent_at + Duration::from_millis(40);
        let mut replacement = w52_focus_snapshot(later, false, false);
        replacement.witnesses[0].path.push_str("_different");
        assert!(park.resume(&w52_focus_visit(&replacement, scope).rows, later).is_none());
        assert!(park.continue_discovery(&replacement, later).is_none());
        replacement.devices.remove(0); // Witness alone rules out an absence.
        assert!(park.continue_discovery(&replacement, later).is_none());
        let mut changed_radio = absent.clone();
        changed_radio.adapter.powered = false;
        assert!(park.continue_discovery(&changed_radio, later).is_none());
        changed_radio.adapter.powered = true;
        changed_radio.witnesses[0].owner = ":1.42".into();
        assert!(park.continue_discovery(&changed_radio, later).is_none());
        assert!(park.resume(&returned(later), later).is_some());
        let end = absent_at + BT_DISCOVERY_RETURN_TTL;
        absent.sampled_at = Some(end - Duration::from_millis(1));
        let twice = park.continue_discovery(&absent, end - Duration::from_millis(1)).unwrap();
        assert!(!twice.live_at(end));
        assert!(twice.resume(&returned(end), end).is_none());

        let pair = bluez_manager::BtPairSession::new(mac, "Synthetic".to_owned());
        let pairing = BtParkedFocus::Pair(row, pair.clone()).continue_discovery(&absent, end).unwrap();
        pair.retire_target();
        assert!(!pairing.live_at(end));
        assert!(pairing.resume(&returned(end), end).is_none());
    }

    #[test]
    fn w52_bluetooth_expired_confirmation_feedback_cannot_cover_new_readback() {
        let at = Instant::now();
        let done = at + Duration::from_millis(1);
        let expires = done + BT_DEVICE_FEEDBACK_TTL;
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        let initial = w52_focus_snapshot(at, false, false);
        let mac = &initial.devices[0].mac;
        let original = BtRowTicket::capture(&initial, mac, at).unwrap();
        let attempt = BtDeviceAttempt::new(scope, 9, original).unwrap();
        attempt.finish(attempt.operation, done, BtDeviceOutcome::PromptExpired);
        let sampled = expires - Duration::from_millis(1);
        let same = w52_focus_snapshot(sampled, false, false);
        let row = BtRowTicket::capture(&same, mac, sampled).unwrap();
        assert_eq!(attempt.matching_display(scope, 9, sampled, BT_FORGET_TTL, &row),
            Some(BtDeviceDisplay::PromptExpired));
        assert!(attempt.allows_new_request(&row));
        let rejoined = w52_focus_snapshot(sampled, true, true);
        let connected = BtRowTicket::capture(&rejoined, mac, sampled).unwrap();
        assert!(attempt.matching_display(scope, 9, sampled, BT_FORGET_TTL, &connected).is_none());
        let mut missing = same;
        missing.devices.remove(0);
        missing.witnesses.remove(0);
        assert_eq!(attempt.detached_display(scope, Some(9), &missing, true, sampled, BT_FORGET_TTL),
            Some(BtDeviceDisplay::PromptExpired));
        assert!(attempt.detached_display(scope, Some(9), &missing, true, expires, BT_FORGET_TTL).is_none());
        assert!(attempt.matching_display(scope, 9, expires, BT_FORGET_TTL, &row).is_none());
        assert!(attempt.terminal_notice(scope, 9, expires, BT_FORGET_TTL, &row).is_none());
    }

    fn w52_focus_visit(snapshot: &BluetoothProbeSnapshot, scope: RadioSettingsVisit) -> BtPresentedVisit {
        let at = snapshot.sampled_at.unwrap();
        let rows = bt_grouped_devices(&snapshot.devices, true).into_iter().flatten()
            .filter_map(|device| BtRowTicket::capture(snapshot, &device.mac, at))
            .map(BtPresentedRow::Device).collect();
        BtPresentedVisit { scope, rows }
    }

    fn w52_publish_focus(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        bp: &mut BigPicture,
        visit: BtPresentedVisit,
        press: bool,
    ) {
        let mut first = Some(visit);
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            if let Some(visit) = first.take() {
                bp.focus.begin(ui, None, press);
                publish_bluetooth_rows(bp, ui.ctx(), visit, false);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_bluetooth_live_pair_group_move_preserves_exact_focus_not_an_old_gesture() {
        let at = Instant::now();
        let later = at + Duration::from_millis(1);
        for (paired, connected, stale_press) in [
            (true, false, false), (true, true, false), (false, true, false), (true, false, true),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(BLUETOOTH, 0.0);
            let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
                owner: Some(7), login_epoch: 2, online: true };
            let previous = w52_focus_snapshot(at, false, false);
            let old = BtRowTicket::capture(&previous, &previous.devices[0].mac, at).unwrap();
            restore_modal_origin(&mut bp, old.id());
            w52_publish_focus(&ctx, &mut textures, &mut bp, w52_focus_visit(&previous, scope), false);
            let mut fresh = w52_focus_snapshot(later, paired, connected);
            fresh.devices.reverse(); // Same names and a displaced index do not decide focus.
            let [saved, available] = bt_grouped_devices(&fresh.devices, true);
            assert_eq!(saved[0].mac, old.target.mac);
            assert_eq!(saved[0].name, available[0].name);
            let next = BtRowTicket::capture(&fresh, &old.target.mac, later).unwrap();
            let other = BtRowTicket::capture(&fresh, &available[0].mac, later).unwrap();
            assert_ne!(old.id(), next.id());
            assert_ne!(next.id(), other.id());
            w52_publish_focus(&ctx, &mut textures, &mut bp, w52_focus_visit(&fresh, scope), stale_press);
            assert_eq!(bp.focus.current, Some(next.id()));
            assert_eq!(bp.settings.last_focus, Some(next.id()));
            assert!(!bp.focus.take_press(), "the old A cannot activate the new button");
            assert!(!old.matches(Some(&(later, fresh)), later, BT_FORGET_TTL));
        }
    }

    #[test]
    fn m26o_bluetooth_same_name_arrival_reorder_disconnect_and_disappearance() {
        let at = Instant::now();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let initial = w52_focus_snapshot(at, true, true);
        let mac = initial.devices[0].mac.clone();
        let old = BtRowTicket::capture(&initial, &mac, at).unwrap();
        restore_modal_origin(&mut bp, old.id());
        w52_publish_focus(&ctx, &mut textures, &mut bp, w52_focus_visit(&initial, scope), false);

        let mut prior = old;
        for (tick, connected, pressed, present) in [
            (1, true, true, true), (2, false, false, true), (3, false, true, false),
        ] {
            let observed = at + Duration::from_millis(tick);
            let mut next = w52_focus_snapshot(observed, true, connected);
            let mut arrival = next.devices[0].clone();
            let mut witness = next.witnesses[0].clone();
            arrival.mac = "02:00:00:00:00:09".into();
            witness.mac = arrival.mac.clone();
            witness.path = "/org/bluez/hci0/dev_02_00_00_00_00_09".into();
            next.devices.insert(0, arrival);
            next.witnesses.insert(0, witness);
            if !present {
                next.devices.retain(|d| d.mac != mac);
                next.witnesses.retain(|d| d.mac != mac);
            }
            let visit = w52_focus_visit(&next, scope);
            let first = BtRowTicket::capture(&next, &next.devices[0].mac, observed).unwrap();
            assert_eq!(visit.rows[0].id(), first.id(), "same-name arrival changes the old index");
            let fresh = BtRowTicket::capture(&next, &mac, observed);
            w52_publish_focus(&ctx, &mut textures, &mut bp, visit, pressed);
            let focus = fresh.as_ref().map_or_else(bt_forget_refresh_origin, BtRowTicket::id);
            assert_eq!(bp.focus.current, Some(focus));
            assert_eq!(bp.settings.last_focus, Some(focus));
            assert_ne!(focus, first.id(), "name, rank, and group cannot substitute for the device");
            assert!(!bp.focus.take_press(), "an old gesture must not be replayed");
            assert!(!prior.matches(Some(&(observed, next)), observed, BT_FORGET_TTL));
            if let Some(ticket) = fresh { prior = ticket; }
        }
    }

    #[test]
    fn w52_bluetooth_poll_carries_manual_scroll_only_on_the_same_object_and_visit() {
        let at = Instant::now();
        let later = at + Duration::from_millis(1);
        for case in ["same", "different_owner", "new_visit", "duplicate", "disappeared"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(BLUETOOTH, 0.0);
            let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
                owner: Some(7), login_epoch: 2, online: true };
            let previous = w52_focus_snapshot(at, true, false);
            let old = BtRowTicket::capture(&previous, &previous.devices[0].mac, at).unwrap();
            restore_modal_origin(&mut bp, old.id());
            w52_publish_focus(&ctx, &mut textures, &mut bp, w52_focus_visit(&previous, scope), false);
            bp.settings.rows_paused = Some(old.id());
            {
                let scroll = bp.scroller("rows");
                scroll.pos = 160.0;
                scroll.target = 180.0;
            }
            let mut fresh = w52_focus_snapshot(later, true, false);
            let mut next_scope = scope;
            match case {
                "different_owner" => fresh.witnesses[0].owner = ":1.99".into(),
                "new_visit" => next_scope.login_epoch += 1,
                "duplicate" => {
                    let duplicate = fresh.devices[0].clone();
                    fresh.devices.push(duplicate);
                }
                "disappeared" => { fresh.devices.remove(0); }
                _ => {}
            }
            let next = BtRowTicket::capture(&fresh, &old.target.mac, later);
            w52_publish_focus(&ctx, &mut textures, &mut bp, w52_focus_visit(&fresh, next_scope), false);
            if case == "same" {
                let next = next.unwrap().id();
                assert_eq!(bp.focus.current, Some(next));
                assert_eq!(bp.settings.rows_paused, Some(next));
                let scroll = bp.scroller("rows");
                assert_eq!((scroll.pos, scroll.target), (160.0, 180.0));
                // The real scrolling policy does not jump on the idle frame;
                // the next independent navigation can reveal that row.
                let bounds = Some((next, 440.0, 506.0));
                assert_eq!(SettingsPageLayout::follow_row(&mut bp.settings.rows_paused, bounds, false, false), None);
                assert_eq!(SettingsPageLayout::follow_row(&mut bp.settings.rows_paused, bounds, false, true), Some((440.0, 506.0)));
            } else {
                assert_eq!(bp.focus.current, Some(bt_forget_refresh_origin()), "{case}");
                assert_eq!(bp.settings.rows_paused, None, "{case}");
            }
        }
    }

    #[test]
    fn w52_bluetooth_back_while_waiting_keeps_the_users_other_device_and_scroll() {
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let at = Instant::now();
        let snap = w52_focus_snapshot(at, false, false);
        let original = BtRowTicket::capture(&snap, &snap.devices[0].mac, at).unwrap();
        let other = BtRowTicket::capture(&snap, &snap.devices[1].mac, at).unwrap().id();
        let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let session = bluez_manager::BtPairSession::new(original.target.mac.clone(), "Fake device".into());
        bp.settings.bt_pair_origin = Some(BtPairOrigin::new(original, scope, &session));
        bp.settings.bt_pair_session = Some(session.clone());
        bp.settings.bt_cache = Some((at, snap));
        restore_modal_origin(&mut bp, other);
        bp.settings.rows_paused = Some(other);
        let sc = bp.scroller("rows");
        sc.pos = 100.0;
        sc.target = 120.0;
        assert!(super::super::consume_active_settings_back(&mut bp));
        assert!(!session.active());
        assert!(bp.settings.bt_pair_session.is_none());
        assert_eq!(bp.focus.current, Some(other));
        assert_eq!(bp.settings.rows_paused, Some(other));
        let sc = bp.scroller("rows");
        assert_eq!((sc.pos, sc.target), (100.0, 120.0));
        assert!(!cancel_pair_back(&mut bp));
    }

    #[test]
    fn w52_pair_progress_follows_only_the_original_live_operation_and_returns_on_back() {
        let at = Instant::now();
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let visit = 19;
        let initial = w52_focus_snapshot(at, false, false);
        let mac = &initial.devices[0].mac;
        let ticket = BtRowTicket::capture(&initial, mac, at).unwrap();
        assert_eq!(ticket.mode, BtRowAction::PairAndConnect);
        let session = bluez_manager::BtPairSession::new(mac.clone(), "fixture".into());
        let attempt = BtDeviceAttempt::new(scope, visit, ticket.clone()).unwrap();
        let same_device_new_op = BtDeviceAttempt::new(scope, visit, ticket.clone()).unwrap();
        let mut origin = BtPairOrigin::new(ticket.clone(), scope, &session).with_operation(attempt.operation);
        assert_eq!(origin.progress_display(&attempt, scope, Some(visit)), Some(BtDeviceDisplay::Requested));
        assert_eq!(origin.progress_display(&same_device_new_op, scope, Some(visit)), None);
        assert_eq!(origin.progress_display(&attempt, scope, Some(visit + 1)), None);
        assert_eq!(origin.progress_display(&attempt, RadioSettingsVisit { login_epoch: 3, ..scope }, Some(visit)), None);
        for action in [BtRowAction::PairAndConnect, BtRowAction::Connect] {
            attempt.accepted(attempt.operation, action);
            assert_eq!(origin.progress_display(&attempt, scope, Some(visit)), Some(BtDeviceDisplay::Accepted(action)));
        }
        let mut replacement = initial.clone();
        replacement.witnesses[0].path.push_str("_replacement");
        let mut replaced = BtDeviceAttempt::new(scope, visit, BtRowTicket::capture(&replacement, mac, at).unwrap()).unwrap();
        std::sync::Arc::get_mut(&mut replaced).unwrap().operation = attempt.operation;
        assert_eq!(origin.progress_display(&replaced, scope, Some(visit)), None);

        origin.progress = Some(BtPairProgress { display: BtDeviceDisplay::Accepted(BtRowAction::Connect),
            last_frame: 1, review: BtPairReviewInput::default(), pointer_armed: true });
        let cancel = Id::unique(("bt-pair-progress-cancel", attempt.operation));
        bp.focus.current = Some(cancel);
        bp.settings.bt_pair_origin = Some(origin);
        bp.settings.bt_pair_session = Some(session.clone());
        bp.settings.bt_cache = Some((at, initial));
        assert!(cancel_pair_back(&mut bp));
        assert!(!session.active());
        assert!(session.visible_prompt().is_none());
        assert_eq!(session.failure(), Some(bluez_manager::BtNativeFailure::Cancelled));
        assert_eq!(bp.focus.current, Some(ticket.id()));
        assert!(cancel_pair_back(&mut bp), "no second Back on the old view");
        attempt.finish(attempt.operation, at, BtDeviceOutcome::TimedOut);
        assert_eq!(bp.settings.bt_pair_origin.as_ref().unwrap().progress_display(&attempt, scope, Some(visit)), None);
    }

    #[test]
    fn held_row_ticket_is_not_reused_on_state_object_or_publication_change() {
        let at = Instant::now();
        let original = sample(at);
        let mac = &original.devices[0].mac;
        let connect = BtRowTicket::capture(&original, mac, at).unwrap();
        let mut blocked = original.clone();
        blocked.adapter.soft_blocked = true;
        assert!(BtRowTicket::capture(&blocked, mac, at).is_none());
        assert_eq!(connect.mode, BtRowAction::Connect);
        assert!(connect.matches(Some(&(at, original.clone())), at, BT_FORGET_TTL));
        assert!(!connect.fresh(at + BT_FORGET_TTL + Duration::from_millis(1), BT_FORGET_TTL));
        let later = at + Duration::from_millis(1);
        let mut changed = sample(later);
        let same = BtRowTicket::capture(&changed, mac, later).unwrap();
        assert!(connect.same_state(&same));
        assert_ne!(connect.id(), same.id()); // W21 pointer lease can't migrate.
        assert!(!connect.matches(Some(&(later, changed.clone())), later, BT_FORGET_TTL));
        changed.devices[0].connected = true;
        changed.witnesses[0].connected = true;
        let disconnect = BtRowTicket::capture(&changed, mac, later).unwrap();
        assert_eq!(disconnect.mode, BtRowAction::Disconnect);
        assert!(!connect.same_state(&disconnect));
        assert_ne!(connect.id(), disconnect.id());
        changed.devices[0].connected = false;
        changed.witnesses[0].connected = false;
        changed.devices[0].paired = false;
        changed.witnesses[0].paired = false;
        let pair = BtRowTicket::capture(&changed, mac, later).unwrap();
        assert_eq!(pair.mode, BtRowAction::PairAndConnect);
        assert_ne!(pair.id(), connect.id());
        changed.witnesses[0].owner = ":1.3".into();
        assert!(!pair.same_state(&BtRowTicket::capture(&changed, mac, later).unwrap()));
        changed.witnesses[0].adapter = "hci1".into();
        assert!(BtRowTicket::capture(&changed, mac, later).is_none());
        changed.witnesses[0].adapter = "hci0".into();
        changed.witnesses.push(changed.witnesses[0].clone());
        assert!(BtRowTicket::capture(&changed, mac, later).is_none());
        changed.witnesses.clear();
        assert!(BtRowTicket::capture(&changed, mac, later).is_none());
    }

    #[test]
    fn w52_bt_attempt_only_reports_matching_operation_and_fresh_object() {
        let now = Instant::now();
        let scope = RadioSettingsVisit { page_epoch: 7, viewport: egui::ViewportId::ROOT,
            owner: Some(8), login_epoch: 2, online: true };
        let snap = sample(now);
        let mac = snap.devices[0].mac.clone();
        let ticket = BtRowTicket::capture(&snap, &mac, now).unwrap();
        let attempt = BtDeviceAttempt::new(scope, 9, ticket.clone()).unwrap();
        let op = attempt.operation;
        assert_eq!(attempt.phase(), BtDevicePhase::Requested);
        assert_eq!(attempt.matching_display(scope, 9, now, BT_FORGET_TTL, &ticket),
            Some(BtDeviceDisplay::Requested));
        assert!(!attempt.allows_new_request(&ticket));
        attempt.accepted(op + 1, BtRowAction::Disconnect);
        attempt.finish(op + 1, now, BtDeviceOutcome::Succeeded);
        assert_eq!(attempt.phase(), BtDevicePhase::Requested);
        attempt.accepted(op, BtRowAction::Connect);
        assert_eq!(attempt.matching_display(scope, 9, now, BT_FORGET_TTL, &ticket),
            Some(BtDeviceDisplay::Accepted(BtRowAction::Connect)));
        assert!(attempt.matching_display(scope, 10, now, BT_FORGET_TTL, &ticket).is_none());
        assert!(attempt.matching_display(RadioSettingsVisit { page_epoch: 8, ..scope },
            9, now, BT_FORGET_TTL, &ticket).is_none());
        assert!(attempt.matching_display(RadioSettingsVisit { login_epoch: 3, ..scope },
            9, now, BT_FORGET_TTL, &ticket).is_none());
        assert!(attempt.matching_display(scope, 9, now + Duration::from_secs(7), BT_FORGET_TTL, &ticket).is_none());

        let completed = now + Duration::from_millis(10);
        attempt.finish(op, completed, BtDeviceOutcome::Failed);
        attempt.accepted(op, BtRowAction::Disconnect); // Old progress cannot reopen terminal.
        attempt.finish(op, completed, BtDeviceOutcome::Succeeded); // Or replace its outcome.
        assert_eq!(attempt.phase(), BtDevicePhase::Terminal { at: completed, outcome: BtDeviceOutcome::Failed });
        assert_eq!(attempt.matching_display(scope, 9, completed, BT_FORGET_TTL, &ticket),
            Some(BtDeviceDisplay::AwaitingReadback));
        assert!(attempt.terminal_notice(scope, 9, completed, BT_FORGET_TTL, &ticket).is_none());
        assert!(!attempt.allows_new_request(&ticket));

        let later = completed + Duration::from_millis(1);
        let newer = sample(later);
        let fresh = BtRowTicket::capture(&newer, &mac, later).unwrap();
        assert_eq!(attempt.matching_display(scope, 9, later, BT_FORGET_TTL, &fresh),
            Some(BtDeviceDisplay::Failed));
        assert_eq!(attempt.terminal_notice(scope, 9, later, BT_FORGET_TTL, &fresh), Some(t!("Action failed")));
        assert!(attempt.terminal_notice(scope, 9, later, BT_FORGET_TTL, &fresh).is_none());
        assert!(attempt.allows_new_request(&fresh));

        // Same visible name and same address are insufficient for any prior
        // operation status, and a different object never receives its result.
        let mut replacement = newer.clone();
        replacement.witnesses[0].owner = ":1.42".into();
        let replaced = BtRowTicket::capture(&replacement, &mac, later).unwrap();
        assert!(attempt.matching_display(scope, 9, later, BT_FORGET_TTL, &replaced).is_none());
        let mut other = w52_focus_snapshot(later, true, false);
        other.devices[0].name = other.devices[1].name.clone();
        let sibling = BtRowTicket::capture(&other, &other.devices[1].mac, later).unwrap();
        assert!(attempt.matching_display(scope, 9, later, BT_FORGET_TTL, &sibling).is_none());
        for (outcome, display) in [
            (BtDeviceOutcome::TimedOut, BtDeviceDisplay::TimedOut),
            (BtDeviceOutcome::Cancelled, BtDeviceDisplay::Cancelled),
        ] {
            let settled = BtDeviceAttempt::new(scope, 9, ticket.clone()).unwrap();
            settled.finish(settled.operation, completed, outcome);
            assert_eq!(settled.matching_display(scope, 9, later, BT_FORGET_TTL, &fresh), Some(display));
            assert!(settled.terminal_notice(scope, 9, completed, BT_FORGET_TTL, &ticket).is_none());
            assert!(settled.allows_new_request(&fresh));
        }
    }

    #[test]
    fn w52_bt_pair_connect_and_disconnect_terminal_need_fresh_matching_state() {
        let base = Instant::now();
        let scope = RadioSettingsVisit { page_epoch: 3, viewport: egui::ViewportId::ROOT,
            owner: Some(5), login_epoch: 2, online: true };
        for (paired, connected, mode, want_paired, want_connected) in [
            (false, false, BtRowAction::PairAndConnect, true, true),
            (true, false, BtRowAction::Connect, true, true),
            (true, true, BtRowAction::Disconnect, true, false),
        ] {
            let initial = w52_focus_snapshot(base, paired, connected);
            let mac = &initial.devices[0].mac;
            let ticket = BtRowTicket::capture(&initial, mac, base).unwrap();
            let attempt = BtDeviceAttempt::new(scope, 1, ticket.clone()).unwrap();
            let op = attempt.operation;
            attempt.accepted(op, mode);
            let mid = base + Duration::from_millis(1);
            if mode == BtRowAction::PairAndConnect {
                attempt.accepted(op, BtRowAction::Connect);
                let pairing = w52_focus_snapshot(mid, true, false);
                let current = BtRowTicket::capture(&pairing, mac, mid).unwrap();
                assert_eq!(attempt.matching_display(scope, 1, mid, BT_FORGET_TTL, &current),
                    Some(BtDeviceDisplay::Accepted(BtRowAction::Connect)));
            }
            let done = base + Duration::from_millis(2);
            attempt.finish(op, done, BtDeviceOutcome::Succeeded);
            let before = w52_focus_snapshot(mid, want_paired, want_connected);
            let outdated = BtRowTicket::capture(&before, mac, mid).unwrap();
            assert_eq!(attempt.matching_display(scope, 1, done, BT_FORGET_TTL, &outdated),
                Some(BtDeviceDisplay::AwaitingReadback));
            assert!(!attempt.allows_new_request(&outdated));
            let after = done + Duration::from_millis(1);
            let opposite = w52_focus_snapshot(after, true, !want_connected);
            let opposite_ticket = BtRowTicket::capture(&opposite, mac, after).unwrap();
            assert_eq!(attempt.matching_display(scope, 1, after, BT_FORGET_TTL, &opposite_ticket),
                Some(BtDeviceDisplay::Unconfirmed));
            let confirmed = w52_focus_snapshot(after, want_paired, want_connected);
            let current = BtRowTicket::capture(&confirmed, mac, after).unwrap();
            assert!(attempt.matching_display(scope, 1, after, BT_FORGET_TTL, &current).is_none());
            assert_eq!(attempt.terminal_notice(scope, 1, after, BT_FORGET_TTL, &current),
                Some(t!("Bluetooth device state updated")));
            assert!(attempt.allows_new_request(&current));
        }
    }

    #[test]
    fn w52_bt_visit_back_or_replacement_retires_presentation_and_reservation_retries_only_fresh() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let at = Instant::now();
        let scope = RadioSettingsVisit { page_epoch: 4, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let original = sample(at);
        let mac = &original.devices[0].mac;
        let original_ticket = BtRowTicket::capture(&original, mac, at).unwrap();
        let mut lease = 0;
        let mut attempt = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            lease = observe_bt_device_visit_scope(&ctx, scope, true).unwrap();
            attempt = reserve_bt_device_attempt(&ctx, scope, lease, &original_ticket);
            assert!(attempt.is_some());
            assert!(reserve_bt_device_attempt(&ctx, scope, lease, &original_ticket).is_none());
            assert!(observe_bt_device_visit_scope(&ctx, scope, false).is_none());
        });
        textures.finish(&mut out);
        let attempt = attempt.unwrap();
        attempt.accepted(attempt.operation, BtRowAction::Connect);
        let mut returned = 0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            returned = observe_bt_device_visit_scope(&ctx, scope, true).unwrap();
            assert_ne!(returned, lease);
            assert!(attempt.matching_display(scope, returned, at, BT_FORGET_TTL, &original_ticket).is_none());
            assert!(reserve_bt_device_attempt(&ctx, scope, lease, &original_ticket).is_none());
            assert!(reserve_bt_device_attempt(&ctx, scope, returned, &original_ticket).is_none());
        });
        textures.finish(&mut out);
        let finished = at + Duration::from_millis(1);
        attempt.finish(attempt.operation, finished, BtDeviceOutcome::TimedOut);
        let later = finished + Duration::from_millis(1);
        let synthetic = sample(later);
        let fresh = BtRowTicket::capture(&synthetic, mac, later).unwrap();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            assert_eq!(observe_bt_device_visit_scope(&ctx, scope, true), Some(returned));
            assert!(attempt.terminal_notice(scope, returned, later, BT_FORGET_TTL, &fresh).is_none());
            assert!(reserve_bt_device_attempt(&ctx, scope, returned, &original_ticket).is_none());
            let retry = reserve_bt_device_attempt(&ctx, scope, returned, &fresh).unwrap();
            assert_ne!(retry.operation, attempt.operation);
            assert!(reserve_bt_device_attempt(&ctx, scope, returned, &fresh).is_none());
        });
        textures.finish(&mut out);

        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let live_scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, ..scope };
        let ui_attempt = BtDeviceAttempt::new(live_scope, 21, original_ticket.clone()).unwrap();
        ui_attempt.accepted(ui_attempt.operation, BtRowAction::Connect);
        let mut snap = original;
        snap.device_readout = ui_attempt.readout(live_scope, 21, at, BT_FORGET_TTL, &original_ticket);
        let row_key = original_ticket.key();
        bp.settings.bt_cache = Some((at, snap));
        let presented = bluetooth_button_presentation(&bp, &row_key, at).unwrap();
        assert_eq!(presented.action, bt_typed_status(t!("Connecting…").into(), bluez_manager::BluetoothDeviceKind::Generic));
        bp.back(1.0);
        assert!(bluetooth_button_presentation(&bp, &row_key, at).is_none_or(|after_back|
            after_back.action != presented.action));
    }

    #[test]
    fn w48_button_text_is_current_ticket_data_not_a_name_parsed_as_status() {
        let at = Instant::now();
        let mut snap = sample(at);
        snap.devices[0].name = "Long peer (Disconnect · 0%)".into();
        snap.devices[0].battery_pct = Some(5);
        let mac = snap.devices[0].mac.clone();
        let ticket = BtRowTicket::capture(&snap, &mac, at).unwrap();
        let mut bp = BigPicture::default();
        bp.settings.bt_cache = Some((at, snap.clone()));
        let shown = bluetooth_button_presentation(&bp, &ticket.key(), at).unwrap();
        assert_eq!(shown.name, snap.devices[0].name);
        assert_eq!(shown.action, format!("{} · {}", t!("Paired"), t!("Connect")));
        assert_eq!(shown.battery, Some(5));
        let forget = bt_forget_device(&snap, &mac, at).unwrap();
        let shown = bluetooth_button_presentation(&bp, &forget.key(), at).unwrap();
        assert_eq!(shown.action, t!("Forget"));
        assert_eq!(shown.battery, None);
        let next = at + Duration::from_millis(1);
        snap.sampled_at = Some(next);
        snap.witnesses[0].owner = ":1.9".into();
        bp.settings.bt_cache = Some((next, snap));
        assert!(bluetooth_button_presentation(&bp, &ticket.key(), next).is_none());
    }

    #[test]
    fn w48_pair_return_follows_original_object_not_same_mac_replacement() {
        let at = Instant::now();
        let mut first = sample(at);
        first.devices[0].paired = false;
        first.witnesses[0].paired = false;
        let mac = first.devices[0].mac.clone();
        let ticket = BtRowTicket::capture(&first, &mac, at).unwrap();
        let session = bluez_manager::BtPairSession::new(mac.clone(), "Fixture".into());
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let bound = BtPairOrigin::new(ticket.clone(), scope, &session);
        assert!(bound.owns_session(&session));
        assert!(!bound.owns_session(&bluez_manager::BtPairSession::new(mac.clone(), "Fixture".into())));
        assert_eq!(bound.return_id(Some(&(at, first.clone())), at), ticket.id());
        let later = at + Duration::from_millis(1);
        let mut refreshed = first;
        refreshed.sampled_at = Some(later);
        refreshed.devices[0].paired = true;
        refreshed.witnesses[0].paired = true;
        let current = BtRowTicket::capture(&refreshed, &mac, later).unwrap();
        assert_ne!(ticket.id(), current.id());
        assert_eq!(bound.return_id(Some(&(later, refreshed.clone())), later), current.id());
        let mut replacement = refreshed.clone();
        replacement.witnesses[0].owner = ":1.99".into();
        assert_eq!(bound.return_id(Some(&(later, replacement)), later), bt_forget_refresh_origin());
        refreshed.witnesses[0].path.push_str("_replacement");
        assert_eq!(bound.return_id(Some(&(later, refreshed.clone())), later), bt_forget_refresh_origin());
        assert_eq!(bound.return_id(Some(&(later, refreshed)), later + BT_FORGET_TTL + Duration::from_millis(1)),
            bt_forget_refresh_origin());
    }

    #[test]
    fn delayed_probe_keeps_sampling_clock_and_old_receipt_cannot_replace_newer() {
        let mut settings = SettingsState::default();
        let now = Instant::now();
        let at = now - Duration::from_secs(9);
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(sample(at)).unwrap();
        settings.bt_rx = Some(rx);
        assert_eq!(drain_bluetooth_probe(&mut settings, || now), Some(now));
        assert!(settings.bt_rx.is_none());
        assert_eq!(settings.bt_cache.as_ref().unwrap().0, at);
        let ticket = BtRowTicket::capture(&settings.bt_cache.as_ref().unwrap().1, "02:00:00:00:00:01", at).unwrap();
        assert!(!ticket.matches(settings.bt_cache.as_ref(), now, BT_FORGET_TTL));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(sample(at - Duration::from_secs(1))).unwrap();
        settings.bt_rx = Some(rx);
        assert!(drain_bluetooth_probe(&mut settings, || now).is_none());
        assert_eq!(settings.bt_cache.as_ref().unwrap().0, at);
        assert!(settings.bt_rx.is_none());
    }

    #[test]
    fn w35_bluetooth_overview_paints_late_probe_in_the_receiving_frame() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);

        // The child inherits this ordinary read, not an active scan.
        let (tx, rx) = std::sync::mpsc::channel();
        bp.settings.bt_rx = Some(rx);
        assert!(enter_bluetooth_overview(&mut bp));
        apply_bluetooth_transition_focus(&mut bp);
        assert!(bp.settings.bt_rx.is_some());

        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(820.0, 680.0));
        let mut sample_at = None;
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                bp.focus.begin(ui, None, false);
                let frame_at = if sample_at.is_none() {
                    let observed_at = Instant::now();
                    tx.send(sample(observed_at)).unwrap();
                    sample_at = Some(observed_at);
                    observed_at - Duration::from_millis(1)
                } else {
                    Instant::now()
                };
                assert!(show_bluetooth_overview(&mut bp, ui, screen, 20.0, 1.0, frame_at));
            },
        );
        textures.finish(&mut output);

        fn paints_count(shape: &egui::Shape) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text == "1",
                egui::Shape::Vec(shapes) => shapes.iter().any(paints_count),
                _ => false,
            }
        }
        assert!(output.shapes.iter().any(|shape| paints_count(&shape.shape)));
        assert_eq!(bp.settings.bt_cache.as_ref().map(|(at, _)| *at), sample_at);
        assert!(bp.settings.bt_rx.is_none());
        assert!(bp.settings.bt_scan.is_none());
    }
}

// UI identity belongs to a previously presented row, not a new row index.
#[derive(Clone)]
enum BtPresentedRow {
    Device(BtRowTicket),
    Forget(BtForgetDevice),
    Scan(&'static str),
}

impl BtPresentedRow {
    fn id(&self) -> Id {
        match self {
            Self::Device(row) => row.id(),
            Self::Forget(device) => device.id(),
            Self::Scan(key) => Id::unique(("bp-set-row", BLUETOOTH, *key)),
        }
    }

    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Device(old), Self::Device(new)) => old.same_state(new)
                && new.observed_at >= old.observed_at,
            (Self::Forget(old), Self::Forget(new)) => old.row.same_state(&new.row)
                && new.row.observed_at >= old.row.observed_at,
            // Focus only. A different Scan/Stop ID still retires the old input
            // in publish_bluetooth_rows and keeps the original worker check.
            (Self::Scan(_), Self::Scan(_)) => true,
            _ => false,
        }
    }

    // Count the whole same-kind address before testing the exact witness.
    // An otherwise matching row does not resolve a conflicting publication.
    fn same_address(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Device(old), Self::Device(new)) => old.target.mac == new.target.mac,
            (Self::Forget(old), Self::Forget(new)) => old.row.target.mac == new.row.target.mac,
            (Self::Scan(_), Self::Scan(_)) => true,
            _ => false,
        }
    }
}

#[derive(Clone)]
struct BtPresentedVisit {
    scope: RadioSettingsVisit,
    rows: Vec<BtPresentedRow>,
}

fn bluetooth_focus_destination(current: Id, old: &BtPresentedVisit, new: &BtPresentedVisit) -> Option<Id> {
    let mut origins = old.rows.iter().filter(|row| row.id() == current);
    let origin = origins.next()?;
    if origins.next().is_some() {
        return Some(bt_forget_refresh_origin());
    }
    let mut candidates = new.rows.iter().filter(|row| old.scope == new.scope && origin.same_address(row));
    let target = candidates.next().filter(|row| candidates.next().is_none() && origin.same_target(row));
    Some(target.map_or_else(bt_forget_refresh_origin, BtPresentedRow::id))
}

#[derive(Clone)]
enum BtParkedFocus {
    Row(BtPresentedRow),
    Pair(BtPresentedRow, std::sync::Arc<bluez_manager::BtPairSession>),
    Discovery {
        row: BtPresentedRow,
        pair: Option<std::sync::Arc<bluez_manager::BtPairSession>>,
        until: Instant,
        absent_at: Instant,
    },
}

// One normal-list interval, measured from the first verified absence.
// A poll, another absence, or a temporary wait cannot extend this lease.
const BT_DISCOVERY_RETURN_TTL: Duration = Duration::from_secs(6);

fn bt_discovery_absence(snap: &BluetoothProbeSnapshot, ticket: &BtRowTicket, now: Instant) -> Option<Instant> {
    let observed = snap.sampled_at?;
    (snap.available && snap.failure.is_none() && snap.adapter.powered && !bt_radio_blocked(snap)
        && observed > ticket.observed_at
        && now.checked_duration_since(observed).is_some_and(|age| age < BT_DISCOVERY_RETURN_TTL)
        && bt_controller(&snap.rfkill).as_ref() == Some(&ticket.controller)
        && !snap.devices.iter().any(|device| device.mac.eq_ignore_ascii_case(&ticket.target.mac))
        && !snap.witnesses.iter().any(|witness| witness.mac.eq_ignore_ascii_case(&ticket.target.mac)
            || witness.adapter == ticket.target.adapter && (witness.owner != ticket.target.owner
                || witness.adapter_address != ticket.target.adapter_address)))
        .then_some(observed)
}

impl BtParkedFocus {
    fn current(&self) -> Option<&BtPresentedRow> {
        match self {
            Self::Row(row) => Some(row),
            Self::Pair(row, session) => (!session.target_retired()).then_some(row),
            Self::Discovery { row, pair, .. } =>
                pair.as_ref().is_none_or(|session| !session.target_retired()).then_some(row),
        }
    }

    fn source_row(&self) -> &BtPresentedRow {
        match self { Self::Row(row) | Self::Pair(row, _) | Self::Discovery { row, .. } => row }
    }

    // A terminal pair return may briefly land on a current row before the
    // worker retires its cache. Keep that original session's revocation fence
    // across the next waiting frame, not a weaker address-only park.
    fn same_focus_object(&self, origin: &BtPresentedRow) -> bool {
        match (self.source_row(), origin) {
            (BtPresentedRow::Device(old), BtPresentedRow::Device(new)) =>
                old.controller == new.controller && old.target.same_object(&new.target)
                    && (!old.target.paired || new.target.paired),
            _ => self.source_row().id() == origin.id(),
        }
    }

    fn live_at(&self, now: Instant) -> bool {
        self.current().is_some()
            && !matches!(self, Self::Discovery { until, .. } if now >= *until)
    }

    fn continue_discovery(&self, snap: &BluetoothProbeSnapshot, now: Instant) -> Option<Self> {
        if !self.live_at(now) { return None; }
        let BtPresentedRow::Device(ticket) = self.current()? else { return None; };
        let observed = bt_discovery_absence(snap, ticket, now)?;
        let (pair, until, absent_at) = match self {
            Self::Row(_) => (None, now.checked_add(BT_DISCOVERY_RETURN_TTL)?, observed),
            Self::Pair(_, session) => (Some(session.clone()), now.checked_add(BT_DISCOVERY_RETURN_TTL)?, observed),
            Self::Discovery { pair, until, absent_at, .. } => (pair.clone(), *until, (*absent_at).max(observed)),
        };
        Some(Self::Discovery { row: BtPresentedRow::Device(ticket.clone()), pair, until, absent_at })
    }

    fn resume(&self, rows: &[BtPresentedRow], now: Instant) -> Option<Id> {
        if !self.live_at(now) { return None; }
        let origin = self.current()?;
        if let Self::Discovery { absent_at, .. } = self {
            let BtPresentedRow::Device(ticket) = origin else { return None; };
            let target = refreshed_bluetooth_device_ticket(ticket, rows)?;
            return (target.observed_at > *absent_at && target.fresh(now, BT_DISCOVERY_RETURN_TTL))
                .then(|| target.id());
        }
        resumed_bluetooth_focus(origin, rows)
    }
}

#[derive(Clone)]
struct BtPublication {
    visit: BtPresentedVisit,
    frame: u64,
    // Focus only. Never register the previous ticket as an action.
    parked: Option<BtParkedFocus>,
}

// Focus only: a Forget row can retain its owner after a link-state change.
fn refreshed_bluetooth_forget_focus(
    origin: &BtForgetDevice,
    rows: &[BtPresentedRow],
) -> Option<Id> {
    let old = &origin.row;
    let mut matches = rows.iter().filter_map(|row| match row {
        BtPresentedRow::Forget(device) if device.row.target.mac == old.target.mac => Some(device),
        _ => None,
    });
    let next = matches.next()?;
    let new = &next.row;
    (matches.next().is_none()
        && new.observed_at > old.observed_at
        && old.target.paired && new.target.paired
        && old.controller == new.controller
        && old.target.same_object(&new.target))
        .then(|| next.id())
}

fn resumed_bluetooth_focus(origin: &BtPresentedRow, rows: &[BtPresentedRow]) -> Option<Id> {
    if let BtPresentedRow::Forget(device) = origin {
        return refreshed_bluetooth_forget_focus(device, rows);
    }
    let BtPresentedRow::Device(ticket) = origin else { return None; };
    // Waiting and direct publications must require the same unique object.
    refreshed_bluetooth_device_ticket(ticket, rows).map(BtRowTicket::id)
}

fn refreshed_bluetooth_device_ticket<'a>(
    origin: &BtRowTicket,
    rows: &'a [BtPresentedRow],
) -> Option<&'a BtRowTicket> {
    let mut candidates = rows.iter().filter_map(|row| match row {
        BtPresentedRow::Device(ticket) if ticket.target.mac == origin.target.mac => Some(ticket),
        _ => None,
    });
    let target = candidates.next()?;
    (candidates.next().is_none() && target.observed_at > origin.observed_at
        && target.controller == origin.controller && origin.target.same_object(&target.target)
        // A formerly paired object becoming unpaired retires the saved-device
        // focus; even the same BlueZ object can now represent a new Pair action.
        && (!origin.target.paired || target.target.paired))
        .then_some(target)
}

// A live publication can change the link or move the exact device across
// groups before an intervening waiting frame. Follow the identity for focus
// alone; the new verb still requires the new action ticket.
fn refreshed_bluetooth_device_focus(
    current: Id,
    old: &[BtPresentedRow],
    rows: &[BtPresentedRow],
    pressed: bool,
) -> Option<Id> {
    let mut origins = old.iter().filter(|row| row.id() == current);
    let origin = origins.next()?;
    if origins.next().is_some() { return None; }
    let origin = match origin {
        BtPresentedRow::Device(ticket) => ticket,
        BtPresentedRow::Forget(device) => {
            // An A aimed at the old Forget row must not park on a newly
            // rebound destructive action. The caller consumes it on Refresh.
            return if pressed { None } else { refreshed_bluetooth_forget_focus(device, rows) };
        }
        BtPresentedRow::Scan(_) => return None,
    };
    refreshed_bluetooth_device_ticket(origin, rows)
        .filter(|target| !origin.same_state(target))
        .filter(|target| {
            // The already published same-object Available -> Saved/connected
            // transition is a one-way logical group move, not a new input
            // lease. Keep that focus even when retiring the original Pair A.
            // Other action changes must not rebound on an old confirmation.
            let promoted = !origin.target.paired && !origin.target.connected
                && (target.target.paired || target.target.connected);
            !pressed || promoted
        })
        .map(BtRowTicket::id)
}

#[cfg(test)]
fn publish_bluetooth_rows(bp: &mut BigPicture, ctx: &egui::Context, visit: BtPresentedVisit, waiting: bool) {
    publish_bluetooth_discovery_rows(bp, ctx, visit, waiting, None, Instant::now());
}

fn publish_bluetooth_discovery_rows(bp: &mut BigPicture, ctx: &egui::Context, visit: BtPresentedVisit,
    waiting: bool, snapshot: Option<&BluetoothProbeSnapshot>, now: Instant) {
    let key = Id::unique(("bp-bt-presented-root", ctx.viewport_id()));
    let frame = ctx.cumulative_frame_nr();
    let mut parked = None;
    if let Some(previous) = ctx.data(|d| d.get_temp::<BtPublication>(key)) {
        let old = &previous.visit;
        let refresh = bt_forget_refresh_origin();
        let mut resumed = None;
        // An in-flight probe is not an empty inventory. Keep the body on
        // Refresh until the first answer, unless the user takes control.
        if let Some(current) = bp.focus.current
            && old.scope == visit.scope && frame <= previous.frame.saturating_add(1)
            && !bp.focus.by_pointer && bp.focus.last_dir.is_none()
            && bp.settings.pending_step.is_none()
            && crate::bigpicture::handoff::focused(ctx)
            && ctx.input(|i| !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released()
                && !i.raw.events.iter().any(|event| matches!(event,
                    egui::Event::PointerButton { .. } | egui::Event::PointerGone)))
        {
            let pressed = bp.focus.controller_press_on(current);
            if current == refresh && bp.settings.last_focus == Some(refresh) {
                // A on the real Refresh row is new intent, not a return
                // from the previous device's gesture.
                if pressed {
                    parked = None;
                } else if waiting {
                    parked = previous.parked.filter(|park| park.live_at(now));
                } else if let Some(origin) = previous.parked.as_ref() {
                    resumed = origin.resume(&visit.rows, now);
                    if resumed.is_none() {
                        parked = snapshot.and_then(|snap| origin.continue_discovery(snap, now));
                    }
                }
            } else if waiting {
                if !pressed {
                    let mut origins = old.rows.iter().filter(|r| r.id() == current && !matches!(r, BtPresentedRow::Scan(_)));
                    if let Some(origin) = origins.next().filter(|_| origins.next().is_none()) {
                        parked = match previous.parked.as_ref().filter(|prior| prior.same_focus_object(origin)) {
                            Some(prior) if prior.live_at(now) => Some(prior.clone()),
                            Some(_) => None, // a retired pair cannot become a weaker generic row
                            None => Some(BtParkedFocus::Row(origin.clone())),
                        };
                    }
                }
            } else {
                // Only a genuine fresh group promotion may retain logical
                // focus from the old A. All old activation edges are consumed
                // by the retarget below, never inherited by the new action.
                resumed = refreshed_bluetooth_device_focus(current, &old.rows, &visit.rows, pressed);
                if !pressed && resumed.is_none() && let Some(snap) = snapshot {
                    let mut origins = old.rows.iter().filter(|row| row.id() == current);
                    if let Some(origin @ BtPresentedRow::Device(_)) = origins.next()
                        && origins.next().is_none()
                    {
                        parked = BtParkedFocus::Row(origin.clone()).continue_discovery(snap, now);
                    }
                }
            }
        }
        let remap = |id| bluetooth_focus_destination(id, old, &visit);
        if let Some(id) = bp.settings.last_focus.and_then(remap)
            && bp.settings.last_focus != Some(id)
        {
            bp.settings.last_focus = Some(id);
            bp.settings.last_row_index = None;
        }
        if let Some(current) = bp.focus.current
            && let Some(id) = resumed.or_else(|| remap(current))
            && current != id
        {
            // The paused marker is logical focus for intentional scrolling,
            // not a row index or permission to replay an old activation.
            let preserve_scroll = old.scope == visit.scope && id != refresh
                && bp.settings.rows_paused == Some(current)
                && bp.focus.last_dir.is_none() && !bp.focus.controller_press_on(current);
            // A/Enter or a contact against old layout cannot land on a new
            // pairing action, Scan, or recycled row. Register fresh geometry.
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.settings.last_row_index = None;
            bp.settings.rows_paused = preserve_scroll.then_some(id);
            bp.settings.pending_step = None;
            restore_modal_origin(bp, id);
        }
    }
    if let Some(BtParkedFocus::Discovery { until, .. }) = &parked {
        ctx.request_repaint_after(until.saturating_duration_since(now));
    }
    ctx.data_mut(|d| d.insert_temp(key, BtPublication { visit, frame, parked }));
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BtForgetDevice {
    row: BtRowTicket,
    name: String,
}

impl BtForgetDevice {
    fn key(&self) -> String { format!("bt-forget-{}", self.row.key()) }

    fn id(&self) -> Id { Id::unique(("bp-set-row", BLUETOOTH, self.key().as_str())) }
}

// The gesture belongs to the exact rendered device and publication, never to
// a fresh lookup of a MAC which could now describe a different object.
fn bt_forget_device(snap: &BluetoothProbeSnapshot, mac: &str, at: Instant) -> Option<BtForgetDevice> {
    let row = BtRowTicket::capture(snap, mac, at)?;
    if !row.target.paired { return None; }
    let dev = snap.devices.iter().find(|d| d.mac.eq_ignore_ascii_case(&row.target.mac))?;
    let identity = bt_identity_marker(snap, dev, &row)?;
    Some(BtForgetDevice { row, name: bt_labelled_name(&bt_display_name(dev), identity.as_deref()) })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct RadioSettingsVisit {
    page_epoch: u64, viewport: egui::ViewportId, owner: Option<model::SteamId>,
    login_epoch: u64, online: bool,
}

impl RadioSettingsVisit {
    pub(in crate::bigpicture) fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Self {
        Self { page_epoch: bp.page_focus_epoch, viewport: ctx.viewport_id(),
            owner: crate::bigpicture::identity::viewer(&f.app.state),
            login_epoch: f.app.state.launch_epoch, online: f.app.state.online() }
    }
}

// A local request is only reserved until the real scoped worker accepts
// the writer and validates its original command. Even worker success is
// not a new UI link state; that comes only from a fresh observed device.
static BT_DEVICE_OPERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
// Ordinary device feedback expires independently of continuously refreshed inventory.
const BT_DEVICE_FEEDBACK_TTL: Duration = Duration::from_secs(4);

fn bt_device_feedback_remaining(at: Instant, now: Instant) -> Option<Duration> {
    BT_DEVICE_FEEDBACK_TTL.checked_sub(now.checked_duration_since(at)?)
        .filter(|remaining| !remaining.is_zero())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtDeviceOutcome { Succeeded, Failed, TimedOut, Cancelled, Rejected, PromptExpired, PermissionDenied, TargetChanged, Unconfirmed }
impl BtDeviceOutcome {
    fn from_failure(reason: bluez_manager::BtNativeFailure) -> Self {
        use bluez_manager::BtNativeFailure as N;
        match reason {
            N::Failed => Self::Failed, N::TimedOut => Self::TimedOut, N::Cancelled => Self::Cancelled,
            N::Rejected => Self::Rejected, N::PromptExpired => Self::PromptExpired, N::PermissionDenied => Self::PermissionDenied,
            N::TargetChanged | N::DaemonNotRunning | N::ControllerMissing => Self::TargetChanged,
            N::Unconfirmed => Self::Unconfirmed,
        }
    }
    fn failure_display(self) -> Option<BtDeviceDisplay> {
        Some(match self {
            Self::Succeeded => return None,
            Self::Failed => BtDeviceDisplay::Failed, Self::TimedOut => BtDeviceDisplay::TimedOut,
            Self::Cancelled => BtDeviceDisplay::Cancelled, Self::Rejected => BtDeviceDisplay::Rejected,
            Self::PromptExpired => BtDeviceDisplay::PromptExpired, Self::PermissionDenied => BtDeviceDisplay::PermissionDenied,
            Self::TargetChanged => BtDeviceDisplay::TargetChanged, Self::Unconfirmed => BtDeviceDisplay::Unconfirmed,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtDevicePhase {
    Requested,
    Accepted(BtRowAction),
    Terminal { at: Instant, outcome: BtDeviceOutcome },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtDeviceDisplay {
    Requested,
    Accepted(BtRowAction),
    AwaitingReadback,
    Failed,
    TimedOut,
    Cancelled,
    Rejected,
    PromptExpired,
    PermissionDenied,
    TargetChanged,
    Unconfirmed,
}

impl BtDeviceDisplay {
    fn pending(self) -> bool {
        matches!(self, Self::Requested | Self::Accepted(_) | Self::AwaitingReadback)
    }

    fn failure_label(self) -> Option<&'static str> {
        (!self.pending()).then(|| self.label())
    }

    fn label(self) -> &'static str {
        match self {
            Self::Requested | Self::AwaitingReadback => t!("Waiting for confirmation"),
            Self::Accepted(BtRowAction::Connect) => t!("Connecting…"),
            Self::Accepted(BtRowAction::PairAndConnect) => steam_system_text(
                "Pairing…", "Appairage…", "Emparejando…", "Сопряжение…", "正在配对…"),
            Self::Accepted(BtRowAction::Disconnect) => steam_system_text(
                "Disconnecting…", "Déconnexion…", "Desconectando…", "Отключение…", "正在断开…"),
            Self::Failed => t!("Action failed"),
            Self::TimedOut => t!("Bluetooth operation timed out"),
            Self::Cancelled => t!("Cancelled"),
            Self::Rejected => steam_system_text("Bluetooth pairing rejected", "Appairage Bluetooth refusé",
                "Emparejamiento Bluetooth rechazado", "Сопряжение Bluetooth отклонено", "蓝牙配对被拒绝"),
            Self::PromptExpired => steam_system_text("Bluetooth pairing prompt expired", "Demande d’appairage Bluetooth expirée",
                "Solicitud de emparejamiento Bluetooth caducada", "Запрос сопряжения Bluetooth истёк", "蓝牙配对确认已过期"),
            Self::PermissionDenied => steam_system_text("Bluetooth permission denied", "Autorisation Bluetooth refusée",
                "Permiso Bluetooth denegado", "Разрешение Bluetooth отклонено", "蓝牙操作权限被拒绝"),
            Self::TargetChanged => steam_system_text("Bluetooth target changed or unavailable", "Appareil ou contrôleur Bluetooth modifié ou indisponible",
                "El dispositivo o controlador Bluetooth cambió o no está disponible", "Устройство или контроллер Bluetooth изменились или недоступны", "蓝牙目标已变更或不可用"),
            Self::Unconfirmed => steam_system_text(
                "Could not confirm device state", "État de l’appareil non confirmé",
                "No se pudo confirmar el estado del dispositivo",
                "Не удалось подтвердить состояние устройства", "未能确认设备状态"),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct BtDeviceReadout {
    operation: u64,
    scope: RadioSettingsVisit,
    visit: u64,
    ticket: BtRowTicket,
    display: BtDeviceDisplay,
}

struct BtDeviceAttempt {
    operation: u64,
    scope: RadioSettingsVisit,
    visit: u64,
    ticket: BtRowTicket,
    phase: std::sync::Mutex<BtDevicePhase>,
    refresh_requested: std::sync::atomic::AtomicBool,
    terminal_reported: std::sync::atomic::AtomicBool,
}

impl BtDeviceAttempt {
    fn new(scope: RadioSettingsVisit, visit: u64, ticket: BtRowTicket) -> Option<std::sync::Arc<Self>> {
        let operation = BT_DEVICE_OPERATION.fetch_update(
            std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed,
            |id| id.checked_add(1),
        ).ok()?;
        Some(std::sync::Arc::new(Self {
            operation, scope, visit, ticket, phase: std::sync::Mutex::new(BtDevicePhase::Requested),
            refresh_requested: std::sync::atomic::AtomicBool::new(false),
            terminal_reported: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    fn phase(&self) -> BtDevicePhase {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn accepted(&self, operation: u64, action: BtRowAction) {
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if self.operation == operation && !matches!(*phase, BtDevicePhase::Terminal { .. }) {
            *phase = BtDevicePhase::Accepted(action);
        }
    }

    fn finish(&self, operation: u64, at: Instant, outcome: BtDeviceOutcome) {
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if self.operation == operation && !matches!(*phase, BtDevicePhase::Terminal { .. }) {
            *phase = BtDevicePhase::Terminal { at, outcome };
        }
    }

    fn allows_new_request(&self, fresh: &BtRowTicket) -> bool {
        // Applies even after Back/new visit: a single reserved writer must
        // settle, and no pre-terminal observation can authorize a retry.
        matches!(self.phase(), BtDevicePhase::Terminal { at, .. } if fresh.observed_at > at)
    }

    fn matches_observation(&self, scope: RadioSettingsVisit, visit: u64, now: Instant,
        ttl: Duration, observed: &BtRowTicket) -> bool
    {
        self.scope == scope && self.visit == visit && observed.observed_at >= self.ticket.observed_at
            && observed.fresh(now, ttl) && observed.controller == self.ticket.controller
            && self.ticket.target.same_object(&observed.target)
    }

    fn expected_state(&self, observed: &BtRowTicket) -> bool {
        match self.ticket.mode {
            BtRowAction::Disconnect => !observed.target.connected,
            BtRowAction::Connect | BtRowAction::PairAndConnect => observed.target.paired && observed.target.connected,
        }
    }

    fn matching_display(&self, scope: RadioSettingsVisit, visit: u64, now: Instant, ttl: Duration,
        observed: &BtRowTicket) -> Option<BtDeviceDisplay>
    {
        if !self.matches_observation(scope, visit, now, ttl, observed) { return None; }
        Some(match self.phase() {
            BtDevicePhase::Requested => BtDeviceDisplay::Requested,
            BtDevicePhase::Accepted(action) => BtDeviceDisplay::Accepted(action),
            BtDevicePhase::Terminal { at, outcome } => {
                bt_device_feedback_remaining(at, now)?;
                if observed.observed_at <= at { BtDeviceDisplay::AwaitingReadback }
                else if self.expected_state(observed) { return None; } // Current state owns the row.
                else { outcome.failure_display().unwrap_or(BtDeviceDisplay::Unconfirmed) }
            }
        })
    }

    fn readout(&self, scope: RadioSettingsVisit, visit: u64, now: Instant, ttl: Duration,
        observed: &BtRowTicket) -> Option<BtDeviceReadout>
    {
        self.matching_display(scope, visit, now, ttl, observed).map(|display| BtDeviceReadout {
            operation: self.operation, scope, visit, ticket: observed.clone(), display,
        })
    }

    fn terminal_notice(&self, scope: RadioSettingsVisit, visit: u64, now: Instant,
        ttl: Duration, observed: &BtRowTicket) -> Option<&'static str>
    {
        if !self.matches_observation(scope, visit, now, ttl, observed) { return None; }
        let BtDevicePhase::Terminal { at, outcome } = self.phase() else { return None; };
        if observed.observed_at <= at || bt_device_feedback_remaining(at, now).is_none()
            || self.terminal_reported.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        Some(match outcome {
            BtDeviceOutcome::Succeeded if self.expected_state(observed) => t!("Bluetooth device state updated"),
            BtDeviceOutcome::Succeeded => BtDeviceDisplay::Unconfirmed.label(),
            outcome => outcome.failure_display()?.label(),
        })
    }

    // If the exact device disappeared, was filtered, or lost its presentation
    // identity, its interactive row cannot carry the terminal reason. Show an
    // anonymous result only after a fresh inventory in the original ROOT visit.
    fn detached_display(&self, scope: RadioSettingsVisit, visit: Option<u64>, snap: &BluetoothProbeSnapshot,
        show_all: bool, now: Instant, ttl: Duration) -> Option<BtDeviceDisplay> {
        let BtDevicePhase::Terminal { at, outcome } = self.phase() else { return None; };
        let sampled = snap.sampled_at?;
        if self.scope != scope || Some(self.visit) != visit || sampled <= at
            || bt_device_feedback_remaining(at, now).is_none()
            || !now.checked_duration_since(sampled).is_some_and(|age| age <= ttl) { return None; }
        if snap.devices.iter().filter(|dev| bt_device_visible(dev, show_all))
            .filter_map(|dev| bt_interactive_row(snap, dev, sampled))
            .any(|(ticket, _)| self.matches_observation(scope, self.visit, now, ttl, &ticket)) { return None; }
        Some(outcome.failure_display().unwrap_or(BtDeviceDisplay::Unconfirmed))
    }
}

fn bt_detached_feedback_row(attempt: Option<&BtDeviceAttempt>, scope: RadioSettingsVisit,
    visit: Option<u64>, snap: &BluetoothProbeSnapshot, show_all: bool, now: Instant,
    ttl: Duration) -> Option<Row> {
    let display = attempt?.detached_display(scope, visit, snap, show_all, now, ttl)?;
    Some(Row::Info { label: bluetooth_status_label().into(), value: display.label().into() })
}

fn push_bt_list_feedback(out: &mut Vec<Row>, state: BluetoothListState, detached: Option<Row>) {
    // The failed action is the useful status until its TTL expires. Do not
    // show a second "Bluetooth devices" row just to repeat the idle filter.
    // The only other ordinary states here describe active scan or visible rows.
    let has_detached = detached.is_some();
    out.extend(detached);
    if !has_detached || !matches!(state,
        BluetoothListState::Filtered | BluetoothListState::EmptyPaired | BluetoothListState::EmptyAll)
    {
        push_bluetooth_empty(out, state);
    }
}

#[derive(Clone, Copy)]
struct BtDeviceVisit {
    scope: RadioSettingsVisit,
    generation: u64,
    frame: u64,
}

// Settings may switch its category without replacing the entire Page. A gap
// or actual leave of the ROOT Bluetooth surface is a new presentation visit,
// even when account, App UI epoch and device address are otherwise the same.
fn bt_device_visit_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-bt-device-visit", ctx.viewport_id()))
}

fn observe_bt_device_visit(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    scope: RadioSettingsVisit) -> Option<u64>
{
    observe_bt_device_visit_scope(ctx, scope, radio_settings_visit_live(bp, f, ctx, BLUETOOTH, scope))
}

fn observe_bt_device_visit_scope(ctx: &egui::Context, scope: RadioSettingsVisit, current: bool) -> Option<u64> {
    let key = bt_device_visit_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        if !current {
            d.remove::<BtDeviceVisit>(key);
            return None;
        }
        let old = d.get_temp::<BtDeviceVisit>(key);
        let generation = if let Some(old) = old.filter(|old| old.scope == scope
            && frame.checked_sub(old.frame).is_some_and(|gap| gap <= 1)) {
            old.generation
        } else {
            BT_DEVICE_OPERATION.fetch_update(std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed, |id| id.checked_add(1)).ok()?
        };
        d.insert_temp(key, BtDeviceVisit { scope, generation, frame });
        Some(generation)
    })
}

fn bt_device_attempt_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-bt-device-attempt", ctx.viewport_id()))
}

fn current_bt_device_attempt(ctx: &egui::Context) -> Option<std::sync::Arc<BtDeviceAttempt>> {
    let key = bt_device_attempt_key(ctx);
    ctx.data(|d| d.get_temp(key))
}

// Only this exact current candidate may create a worker. No automatic retry.
fn reserve_bt_device_attempt(ctx: &egui::Context, scope: RadioSettingsVisit, visit: u64,
    ticket: &BtRowTicket) -> Option<std::sync::Arc<BtDeviceAttempt>>
{
    let key = bt_device_attempt_key(ctx);
    let visit_key = bt_device_visit_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        if !d.get_temp::<BtDeviceVisit>(visit_key).is_some_and(|live|
            live.scope == scope && live.generation == visit && live.frame == frame) {
            return None;
        }
        if d.get_temp::<std::sync::Arc<BtDeviceAttempt>>(key)
            .is_some_and(|attempt| !attempt.allows_new_request(ticket)) {
            return None;
        }
        let attempt = BtDeviceAttempt::new(scope, visit, ticket.clone())?;
        d.insert_temp(key, attempt.clone());
        Some(attempt)
    })
}

fn refresh_after_bt_device_terminal(bp: &mut BigPicture, ctx: &egui::Context,
    scope: RadioSettingsVisit, visit: Option<u64>) {
    let Some(attempt) = current_bt_device_attempt(ctx) else { return; };
    let BtDevicePhase::Terminal { at, .. } = attempt.phase() else { return; };
    // An old visit's result never resets, renames, or reports a new visit.
    // The next real inventory publication still needs to postdate the write.
    if attempt.scope != scope || Some(attempt.visit) != visit
        || attempt.refresh_requested.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if bp.settings.bt_cache.as_ref().is_none_or(|(sample, _)| *sample <= at) {
        bp.settings.bt_cache = None;
        bp.settings.bt_rx = None; // Existing ordinary readback path; not discovery.
    }
}

// Return focus to an actual current row for the originally admitted object,
// never resolve a delayed pairing prompt by address/name alone.
pub(super) struct BtPairOrigin {
    ticket: BtRowTicket,
    pair_name: String,
    scope: RadioSettingsVisit,
    session: std::sync::Weak<bluez_manager::BtPairSession>,
    operation: Option<u64>,
    progress: Option<BtPairProgress>,
}

impl BtPairOrigin {
    fn new(ticket: BtRowTicket, scope: RadioSettingsVisit,
        session: &std::sync::Arc<bluez_manager::BtPairSession>) -> Self
    {
        Self { ticket, pair_name: String::new(), scope, session: std::sync::Arc::downgrade(session),
            operation: None, progress: None }
    }

    fn with_pair_name(mut self, pair_name: String) -> Self {
        let clean: String = pair_name.chars().filter(|c| !c.is_control()).collect();
        self.pair_name = clean.trim().to_owned();
        self
    }

    fn with_operation(mut self, operation: u64) -> Self {
        self.operation = Some(operation);
        self
    }

    // This is a presentation of the existing pairing transaction, not a new
    // command or a substitute authorization for any Agent1 prompt.
    fn progress_display(&self, attempt: &BtDeviceAttempt, scope: RadioSettingsVisit,
        visit: Option<u64>) -> Option<BtDeviceDisplay>
    {
        if self.operation != Some(attempt.operation) || self.scope != scope
            || attempt.scope != scope || visit != Some(attempt.visit)
            || self.ticket.mode != BtRowAction::PairAndConnect || !self.same_object(&attempt.ticket)
        {
            return None;
        }
        match attempt.phase() {
            BtDevicePhase::Requested => Some(BtDeviceDisplay::Requested),
            BtDevicePhase::Accepted(action @ (BtRowAction::PairAndConnect | BtRowAction::Connect)) =>
                Some(BtDeviceDisplay::Accepted(action)),
            _ => None, // The existing fresh-inventory readback owns terminal messages.
        }
    }

    fn owns_session(&self, session: &std::sync::Arc<bluez_manager::BtPairSession>) -> bool {
        self.session.upgrade().is_some_and(|original| std::sync::Arc::ptr_eq(&original, session))
            && self.ticket.target.mac.eq_ignore_ascii_case(&session.mac)
    }

    fn same_object(&self, row: &BtRowTicket) -> bool {
        let old = &self.ticket.target;
        let new = &row.target;
        old.owner == new.owner && old.adapter == new.adapter
            && old.adapter_address == new.adapter_address && old.path == new.path
            && old.mac == new.mac && old.address_type == new.address_type
            && self.ticket.controller == row.controller
    }

    fn return_id(&self, cache: Option<&(Instant, BluetoothProbeSnapshot)>, now: Instant) -> Id {
        cache.and_then(|(at, snap)| BtRowTicket::capture(snap, &self.ticket.target.mac, *at))
            .filter(|row| row.fresh(now, BT_FORGET_TTL) && self.same_object(row))
            .map_or_else(bt_forget_refresh_origin, |row| row.id())
    }

    fn current_parent(&self, bp: &BigPicture) -> bool {
        matches!(bp.page(), Page::Settings) && bp.settings.section == BLUETOOTH
            && bp.settings.bluetooth_overview_parent.is_none()
            && self.scope.viewport == egui::ViewportId::ROOT
            && self.scope.page_epoch == bp.page_focus_epoch
    }
}

#[derive(Default)]
struct BtForgetInput { seen: bool, prior_confirm_focus: bool, pointer_idle: bool, pointer_press: bool }
impl BtForgetInput {
    fn confirm(&mut self, focused: bool, controller: bool, pressed: bool, down: bool,
        released: bool, inside: bool, clicked: bool) -> bool {
        // Opening gesture is never its own confirmation. Controller must
        // have independently reached the confirm control on an earlier draw.
        if !self.seen { self.seen = true; return false; }
        if pressed { self.pointer_press = self.pointer_idle && inside; }
        let pointer = released && self.pointer_press && inside && clicked;
        let pad = controller && focused && self.prior_confirm_focus && !pressed && !down && !released;
        if released { self.pointer_press = false; }
        if !pressed && !down && !released { self.pointer_idle = true; self.pointer_press = false; }
        self.prior_confirm_focus = focused;
        pointer || pad
    }
}

pub(super) struct BtForgetConfirm {
    device: BtForgetDevice, generation: Instant, scope: RadioSettingsVisit, origin: Id,
    input: BtForgetInput, cancelled: bool,
}

impl BtForgetConfirm {
    fn current_parent(&self, bp: &BigPicture) -> bool {
        self.scope.viewport == egui::ViewportId::ROOT
            && self.scope.page_epoch == bp.page_focus_epoch
            && matches!(bp.page(), Page::Settings)
            && bp.settings.section == BLUETOOTH
            && bp.settings.bluetooth_overview_parent.is_none()
    }

    fn retire(&self, bp: &mut BigPicture, scope: RadioSettingsVisit) {
        // A retired review may fence its own input but must not retarget a
        // new page, login or viewport to the previous owner's Refresh row.
        if self.scope == scope && self.current_parent(bp) {
            bp.settings.pending_step = None;
            restore_bt_pair_origin(bp, bt_forget_refresh_origin());
        } else {
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
    }

    fn same_generation(&self, cache: Option<&(Instant, BluetoothProbeSnapshot)>, scope: RadioSettingsVisit, now: Instant) -> bool {
        self.scope == scope && cache.is_some_and(|(at, snap)| *at == self.generation
            && now.checked_duration_since(*at).is_some_and(|age| age < BT_FORGET_TTL)
            && bt_forget_device(snap, &self.device.row.target.mac, *at).as_ref() == Some(&self.device))
    }
}

// Only Linux has the native Bluetooth writer. The confirmation frontend
// and its pure state tests are shared, but no writer must mean no admission.
fn bt_forget_writer_available() -> bool {
    #[cfg(target_os = "linux")]
    { BT_JOB.try_lock().is_ok() }
    #[cfg(not(target_os = "linux"))]
    { false }
}

fn bt_forget_scope_ready(
    bp: &BigPicture, demo: bool, exiting: bool, focused: bool, viewport: egui::ViewportId,
    writer_available: bool,
) -> bool {
    matches!(bp.page(), Page::Settings) && bp.settings.section == BLUETOOTH
        && bp.settings.bluetooth_overview_parent.is_none() && !bp.osk_open()
        && !demo && !exiting && focused
        && viewport == egui::ViewportId::ROOT
        && bp.settings.bt_scan.is_none()
        && !bp.settings.bt_pair_session.as_ref().is_some_and(|s| s.active())
        && writer_available
}

fn bt_forget_scope_open(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    bt_forget_scope_ready(
        bp, f.app.demo, f.app.exiting, crate::bigpicture::handoff::focused(ctx),
        ctx.viewport_id(), bt_forget_writer_available(),
    )
}

fn bt_forget_refresh_origin() -> Id { Id::unique(("bp-set-row", BLUETOOTH, BT_REFRESH_KEY)) }

fn open_bt_forget(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    device: BtForgetDevice, scope: RadioSettingsVisit,
) {
    // No mutation on the first press. Refuse to retarget a stale rendered row.
    bp.settings.bt_forget_confirm = None;
    if !bt_forget_scope_open(bp, f, ctx) {
        f.actions.push(Action::Toast(t!("Another Bluetooth change is pending").into()));
        return;
    }
    let modal = BtForgetConfirm { generation: device.row.observed_at, origin: device.id(),
        device, scope, input: BtForgetInput::default(), cancelled: false };
    if !modal.same_generation(bp.settings.bt_cache.as_ref(), RadioSettingsVisit::current(bp, f, ctx), Instant::now()) {
        f.actions.push(Action::Toast(t!("Bluetooth unavailable").into()));
        return;
    }
    bp.settings.bt_forget_confirm = Some(modal);
    bp.focus.take_press();
    ctx.request_repaint();
}

struct BtForgetReviewLayout {
    card: Rect,
    title_box: Rect,
    address_box: Rect,
    buttons: [Rect; 2],
    title: std::sync::Arc<egui::Galley>,
    address: std::sync::Arc<egui::Galley>,
    labels: [std::sync::Arc<egui::Galley>; 2],
}

fn bt_forget_review_layout(
    p: &egui::Painter,
    bounds: Rect,
    s: f32,
    text_scale: f32,
    title: &str,
    address: &str,
    labels: [&str; 2],
) -> BtForgetReviewLayout {
    let card = Rect::from_center_size(bounds.center(),
        vec2((560.0 * s).min(bounds.width()), (260.0 * s).min(bounds.height())));
    let gap = (9.0 * s).min(card.width() * 0.06).min(card.height() * 0.045);
    let edge_x = (18.0 * s).min(card.width() * 0.13);
    let edge_y = (16.0 * s).min(card.height() * 0.065);
    let left = card.left() + edge_x;
    let right = card.right() - edge_x;
    let y_bottom = card.bottom() - edge_y;
    let button_h = (50.0 * s).max(27.0 * s * text_scale).min(card.height() * 0.40);
    let button_top = y_bottom - button_h;
    let buttons = [
        Rect::from_min_max(pos2(left, button_top), pos2(card.center().x - gap * 0.5, y_bottom)),
        Rect::from_min_max(pos2(card.center().x + gap * 0.5, button_top), pos2(right, y_bottom)),
    ];
    let address_bottom = button_top - gap;
    let address_h = (25.0 * s * text_scale).min(card.height() * 0.22);
    let address_box = Rect::from_min_max(pos2(left, address_bottom - address_h), pos2(right, address_bottom));
    let title_box = Rect::from_min_max(pos2(left, card.top() + edge_y), pos2(right, address_box.top() - gap));

    // Fit the complete identifier and translated actions in their own bands.
    // Only these control texts shrink when the real compact viewport requires it.
    let fit = |text: &str, mut font: egui::FontId, limit: egui::Vec2| {
        let limit = limit.max(vec2(1.0, 1.0));
        let mut full = p.layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER);
        // The first proportional estimate is not a layout receipt. Hinted
        // faces and fontless/fallback glyphs have quantized advances: at a
        // compact viewport, the smaller font can still overrun the band.
        // Remeasure the complete, unelided label after each bounded shrink.
        for _ in 0..8 {
            if full.size().x <= limit.x && full.size().y <= limit.y {
                return full;
            }
            let k = (limit.x / full.size().x.max(1.0))
                .min(limit.y / full.size().y.max(1.0));
            let next = (font.size * k * 0.94).min(font.size - 0.25).max(1.0);
            if next >= font.size {
                return full;
            }
            font.size = next;
            full = p.layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER);
        }
        // A pathologically narrow viewport may not fit even the minimum
        // size. Retain the complete text and existing clipping, never elide
        // a device identifier or action to claim a successful fit.
        if (full.size().x > limit.x || full.size().y > limit.y) && font.size > 1.0 {
            font.size = 1.0;
            return p.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
        }
        full
    };
    let font = w::font_semibold(23.0 * s * text_scale);
    let wrapped = |font: egui::FontId, max_rows| {
        let mut job = egui::text::LayoutJob::simple(title.to_owned(), font,
            Color32::PLACEHOLDER, title_box.width().max(1.0));
        job.wrap.max_rows = max_rows;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        job.halign = egui::Align::Center;
        p.layout_job(job)
    };
    let mut heading = wrapped(font.clone(), 4);
    for rows in (1..4).rev() {
        if heading.size().y <= title_box.height() {
            break;
        }
        heading = wrapped(font.clone(), rows);
    }
    if heading.size().y > title_box.height() {
        let mut tighter = font;
        tighter.size = (tighter.size * (title_box.height() / heading.size().y.max(1.0)) * 0.94).max(1.0);
        heading = wrapped(tighter, 1);
    }
    let address = fit(address, w::font(17.0 * s * text_scale), address_box.size());
    let labels = std::array::from_fn(|i| {
        let cap = buttons[i].size() - vec2(gap, gap);
        fit(labels[i], w::font_semibold(19.0 * s * text_scale), cap)
    });
    BtForgetReviewLayout { card, title_box, address_box, buttons, title: heading, address, labels }
}

fn restore_closed_bt_forget(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    modal: &BtForgetConfirm,
    scope: RadioSettingsVisit,
    now: Instant,
) -> bool {
    if modal.scope != scope || !modal.current_parent(bp) {
        return false;
    }
    let refresh = bt_forget_refresh_origin();
    let known = if modal.device.row.matches(bp.settings.bt_cache.as_ref(), now, BT_FORGET_TTL) {
        modal.origin
    } else {
        refresh
    };
    let key = Id::unique(("bp-bt-presented-root", ctx.viewport_id()));
    let mut rows = ctx.data(|d| d.get_temp::<BtPublication>(key))
        .filter(|publication| publication.visit.scope == scope)
        .map(|publication| publication.visit.rows).unwrap_or_default();
    rows.retain(|row| matches!(row, BtPresentedRow::Forget(device)
        if known != refresh && row.id() == known && device == &modal.device));
    let origin = if rows.len() == 1 { known } else { rows.clear(); refresh };
    let parked = Some(BtParkedFocus::Row(BtPresentedRow::Forget(modal.device.clone())));
    // Reading the frame number inside data_mut would re-enter the Context lock.
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(key, BtPublication {
        visit: BtPresentedVisit { scope, rows },
        frame,
        parked,
    }));
    bp.osk.reset_focus();
    restore_bt_pair_origin(bp, origin);
    true
}

fn show_bt_forget_modal(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) -> bool {
    let Some(mut modal) = bp.settings.bt_forget_confirm.take() else { return false };
    let ctx = ui.ctx();
    if drain_receipts(f, &BT_RECEIPTS) { bp.settings.bt_cache = None; bp.settings.bt_rx = None; }
    let now = Instant::now();
    let scope = RadioSettingsVisit::current(bp, f, ctx);
    if modal.cancelled {
        restore_closed_bt_forget(bp, ctx, &modal, scope, now);
        return false;
    }
    let valid = bt_forget_scope_open(bp, f, ctx)
        && modal.same_generation(bp.settings.bt_cache.as_ref(), scope, now);
    if !valid {
        modal.retire(bp, scope);
        ctx.request_repaint();
        return true;
    }
    ctx.request_repaint_after(BT_FORGET_TTL.saturating_sub(now.saturating_duration_since(modal.generation)));
    let cancel = Id::unique("bt-forget-cancel");
    let confirm = Id::unique("bt-forget-confirm");
    let fresh = !modal.input.seen;
    bp.focus.current = Some(pair_focus(fresh, bp.focus.current, cancel, Some(confirm)));
    if fresh { bp.focus.take_press(); }
    bp.preferred = Some(cancel);
    let screen = ctx.content_rect();
    let s = f.s;
    let p = ui.painter().clone();
    let bounds = screen.intersect(p.clip_rect());
    if !bounds.is_positive() {
        bp.settings.bt_forget_confirm = Some(modal);
        return true;
    }
    let radius = paint::radius(10.0 * s);
    let steam = bp.is_steam_skin();
    let bg = if steam { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let fg = if steam { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let text_scale = if steam {
        use crate::bigpicture::steam_ui::settings_paint::{settings_text_scale_pct, text_scale_factor};
        text_scale_factor(settings_text_scale_pct(ctx))
    } else { 1.0 };
    let title = format!("{} · {}", t!("Forget"), modal.device.name.chars().filter(|c| !c.is_control()).take(80).collect::<String>());
    let layout = bt_forget_review_layout(&p, bounds, s, text_scale, &title,
        &modal.device.row.target.mac, [t!("Cancel"), t!("Forget")]);
    p.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(185));
    p.rect_filled(layout.card, radius, bg);
    for (galley, rect) in [(layout.title, layout.title_box), (layout.address, layout.address_box)] {
        let label = galley.job.text.clone();
        paint::line_galley(&p.with_clip_rect(rect), rect.center(), Align2::CENTER_CENTER,
            &label, galley, fg);
    }
    let [cancel_rect, confirm_rect] = layout.buttons;
    let controller = bp.focus.controller_press_on(confirm);
    let cancel_hit = bp.focus.item(ui, cancel, cancel_rect, bounds, Place::Bar);
    let confirm_hit = bp.focus.item(ui, confirm, confirm_rect, bounds, Place::Bar);
    for (i, (galley, focused)) in layout.labels.into_iter().zip([cancel_hit.focused, confirm_hit.focused]).enumerate() {
        let rect = layout.buttons[i];
        let destructive = i == 1;
        p.rect_filled(rect, radius, if focused && destructive { f.t.danger } else if focused { f.t.accent } else { f.t.surface_hover });
        let label = galley.job.text.clone();
        paint::line_galley(&p.with_clip_rect(rect), rect.center(), Align2::CENTER_CENTER,
            &label, galley, if focused && destructive { Color32::WHITE } else if focused { f.t.on_accent } else { fg });
    }
    let (pressed, down, released, inside, esc) = ui.input(|i| (i.pointer.primary_pressed(),
        i.pointer.primary_down(), i.pointer.primary_released(),
        i.pointer.interact_pos().is_some_and(|p| confirm_rect.contains(p)), i.key_pressed(egui::Key::Escape)));
    let clicked = confirm_hit.response.as_ref().is_some_and(|r| r.clicked());
    let submit = modal.input.confirm(confirm_hit.focused, controller && confirm_hit.activated,
        pressed, down, released, inside, clicked);
    if esc || (!fresh && cancel_hit.activated) {
        restore_closed_bt_forget(bp, ctx, &modal, scope, now);
        ctx.request_repaint();
        return true;
    }
    if submit {
        // Consume the ticket before scheduling anything; recheck exact current generation
        // and target a second time on the confirmed action, never choose a different row.
        if bt_forget_scope_open(bp, f, ctx) && modal.same_generation(bp.settings.bt_cache.as_ref(),
            RadioSettingsVisit::current(bp, f, ctx), Instant::now()) {
            let rfkill = bp.settings.bt_cache.as_ref().map(|(_, snap)| snap.rfkill.clone()).unwrap_or_default();
            if let Ok(cmd) = bluez_manager::build_remove_forget_cmd(&modal.device.row.target.mac) {
                bp.settings.bt_cache = None; bp.settings.bt_rx = None;
                spawn_bt_job(f, ctx.clone(), vec![cmd], rfkill, None, Some(modal.device), None);
            }
        }
        restore_modal_origin(bp, bt_forget_refresh_origin());
        ctx.request_repaint();
        return true;
    }
    bp.settings.bt_forget_confirm = Some(modal);
    true
}

#[cfg(test)]
mod w25_bt_forget_tests {
    use super::*;

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn w33_bt_forget_without_native_writer_cannot_open() {
        assert!(!bt_forget_writer_available());
    }

    fn fixture(at: Instant) -> BluetoothProbeSnapshot {
        BluetoothProbeSnapshot { available: true,
            adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
            devices: vec![bluez_manager::BluetoothDeviceInfo { mac: "AA:BB:CC:DD:EE:FF".into(),
                name: "Fixture".into(), kind: bluez_manager::BluetoothDeviceKind::Generic, paired: true, connected: true, rssi: None, battery_pct: None }],
            rfkill: vec![], sampled_at: Some(at),
            witnesses: vec![bluez_manager::BtDeviceWitness {
                owner: ":1.7".into(), adapter: "hci0".into(), adapter_address: "00:11:22:33:44:55".into(),
                path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(), mac: "AA:BB:CC:DD:EE:FF".into(),
                address_type: "public".into(), paired: true, connected: true,
            }],
            device_readout: None, ..Default::default()
        }
    }
    #[test]
    fn w25_forget_same_generation_exact_unique_address_and_disconnect() {
        let now = Instant::now(); let mut snap = fixture(now);
        let device = bt_forget_device(&snap, "aa:bb:cc:dd:ee:ff", now).unwrap();
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let modal = BtForgetConfirm { device, generation: now, scope, origin: Id::new("fixture"), input: Default::default(), cancelled: false };
        assert!(modal.same_generation(Some(&(now, snap.clone())), scope, now));
        assert!(!modal.same_generation(Some(&(now + Duration::from_millis(1), snap.clone())), scope, now));
        assert!(!modal.same_generation(Some(&(now, snap.clone())), RadioSettingsVisit { login_epoch: 3, ..scope }, now));
        assert!(!modal.same_generation(Some(&(now, snap.clone())), scope, now + BT_FORGET_TTL));
        assert!(bt_forget_device(&snap, "AA:BB:CC:DD:EE:00", now).is_none());
        snap.devices[0].connected = false;
        assert!(!modal.same_generation(Some(&(now, snap.clone())), scope, now));
        snap.devices[0].connected = true; snap.devices.push(snap.devices[0].clone());
        assert!(bt_forget_device(&snap, "AA:BB:CC:DD:EE:FF", now).is_none());
        snap.devices.pop(); snap.devices[0].paired = false;
        assert!(bt_forget_device(&snap, "AA:BB:CC:DD:EE:FF", now).is_none());
        snap.devices[0].paired = true; snap.available = false;
        assert!(bt_forget_device(&snap, "AA:BB:CC:DD:EE:FF", now).is_none());
    }
    #[test]
    fn w41_forget_modal_rejects_replacement_owner_path_controller_type_and_duplicate_witness() {
        let at = Instant::now();
        let snap = fixture(at);
        let mac = "AA:BB:CC:DD:EE:FF";
        let device = bt_forget_device(&snap, mac, at).unwrap();
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let origin = device.id();
        let modal = BtForgetConfirm { device, generation: at, scope, origin, input: Default::default(), cancelled: false };
        let changes: [fn(&mut bluez_manager::BtDeviceWitness); 6] = [
            |w| w.owner = ":1.8".into(),
            |w| w.adapter = "hci1".into(),
            |w| w.adapter_address = "00:11:22:33:44:66".into(),
            |w| w.path.push_str("_replaced"),
            |w| w.address_type = "random".into(),
            |w| w.connected = false,
        ];
        for change in changes {
            let mut replaced = snap.clone();
            change(&mut replaced.witnesses[0]);
            assert!(!modal.same_generation(Some(&(at, replaced)), scope, at));
        }
        let mut incomplete = snap.clone();
        incomplete.witnesses.clear();
        assert!(bt_forget_device(&incomplete, mac, at).is_none());
        let mut duplicate = snap.clone();
        duplicate.witnesses.push(snap.witnesses[0].clone());
        assert!(bt_forget_device(&duplicate, mac, at).is_none());
        let mut refreshed = snap;
        let new_at = at + Duration::from_millis(1);
        refreshed.sampled_at = Some(new_at);
        let new = bt_forget_device(&refreshed, mac, new_at).unwrap();
        assert_ne!(new.id(), modal.origin);
        assert!(!modal.same_generation(Some(&(new_at, refreshed)), scope, new_at));
    }

    #[test]
    fn w52_bluetooth_pending_probe_restores_only_uninterrupted_unique_device_focus() {
        let at = Instant::now();
        let next = at + Duration::from_millis(1);
        let mac = "AA:BB:CC:DD:EE:FF";
        let mut snap = fixture(at);
        let original = BtPresentedRow::Device(BtRowTicket::capture(&snap, mac, at).unwrap());
        snap.sampled_at = Some(next);
        snap.devices[0].connected = false;
        snap.witnesses[0].connected = false;
        let new = BtRowTicket::capture(&snap, mac, next).unwrap();
        let refreshed = BtPresentedRow::Device(new.clone());
        assert!(!original.same_target(&refreshed));
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let refresh = bt_forget_refresh_origin();
        for case in ["same", "gone", "duplicate", "replacement", "login", "direction", "press", "gap"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            restore_modal_origin(&mut bp, original.id());
            let paint = |bp: &mut BigPicture, textures: &mut crate::test_textures::FrameTextures, visit: BtPresentedVisit, waiting, dir, press| {
                let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    bp.focus.begin(ui, dir, press);
                    publish_bluetooth_rows(bp, &ctx, visit.clone(), waiting);
                });
                textures.finish(&mut output);
            };
            paint(&mut bp, &mut textures, BtPresentedVisit { scope, rows: vec![original.clone()] }, false, None, false);
            let empty = BtPresentedVisit { scope, rows: vec![] };
            paint(&mut bp, &mut textures, empty.clone(), true, None, false);
            assert_eq!(bp.focus.current, Some(refresh));
            paint(&mut bp, &mut textures, empty, true, (case == "direction").then_some(Dir::Down), false);
            if case == "gap" {
                let mut output = ctx.run_ui(Default::default(), |_| {});
                textures.finish(&mut output);
            }
            let mut result = BtPresentedVisit { scope, rows: vec![refreshed.clone()] };
            match case {
                "gone" => result.rows.clear(),
                "duplicate" => result.rows.push(refreshed.clone()),
                "replacement" => {
                    let mut other = new.clone();
                    other.target.owner.push('9');
                    result.rows = vec![BtPresentedRow::Device(other)];
                }
                "login" => result.scope.login_epoch += 1,
                _ => {}
            }
            paint(&mut bp, &mut textures, result, false, None, case == "press");
            let expected = if case == "same" { refreshed.id() } else { refresh };
            assert_eq!(bp.focus.current, Some(expected), "{case}");
            assert_eq!(bp.settings.last_focus, Some(expected), "{case}");
            assert!(!bp.focus.controller_press_on(refreshed.id()), "{case}");
            // A later publication must not resurrect a discarded return.
            paint(&mut bp, &mut textures, BtPresentedVisit { scope, rows: vec![refreshed.clone()] }, false, None, false);
            assert_eq!(bp.focus.current, Some(expected), "{case}");
        }
    }

    #[test]
    fn w52_bluetooth_direct_refresh_restores_only_fresh_same_address_without_input() {
        const MAC: &str = "AA:BB:CC:DD:EE:FF";
        let at = Instant::now();
        let next = at + Duration::from_millis(1);
        let previous = BtRowTicket::capture(&fixture(at), MAC, at).unwrap();
        let original = BtPresentedRow::Device(previous.clone());
        let mut sample = fixture(next);
        sample.devices[0].connected = false;
        sample.witnesses[0].connected = false;
        let new = BtRowTicket::capture(&sample, MAC, next).unwrap();
        assert_ne!(original.id(), new.id());
        assert!(!previous.matches(Some(&(next, sample.clone())), next, BT_FORGET_TTL));
        assert!(new.matches(Some(&(next, sample)), next, BT_FORGET_TTL));

        let mut neighbor = new.clone();
        neighbor.target.mac = "AA:BB:CC:DD:EE:00".into();
        neighbor.target.path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_00".into();
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        for case in ["same", "gone", "duplicate", "replacement", "old_sample", "pairing",
                     "controller", "login", "direction", "press", "unfocused", "gap",
                     "pointer_down", "pointer_gone"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            restore_modal_origin(&mut bp, original.id());
            let paint = |bp: &mut BigPicture, textures: &mut crate::test_textures::FrameTextures, visit: BtPresentedVisit, dir, press, focused, events| {
                let mut output = ctx.run_ui(egui::RawInput { focused, events, ..Default::default() }, |ui| {
                    bp.focus.begin(ui, dir, press);
                    publish_bluetooth_rows(bp, &ctx, visit.clone(), false);
                });
                textures.finish(&mut output);
            };
            paint(&mut bp, &mut textures, BtPresentedVisit { scope, rows: vec![original.clone()] }, None, false, true, vec![]);
            if case == "gap" {
                let mut output = ctx.run_ui(Default::default(), |_| {});
                textures.finish(&mut output);
            }

            let mut result = BtPresentedVisit { scope, rows: vec![BtPresentedRow::Device(neighbor.clone())] };
            let mut candidate = new.clone();
            match case {
                "duplicate" | "replacement" => candidate.target.owner.push('9'),
                "old_sample" => candidate.observed_at = at,
                "pairing" => {
                    candidate.target.paired = false;
                    candidate.mode = BtRowAction::for_device(false, candidate.target.connected);
                }
                "controller" => candidate.controller = Some((9, "hci0".into())),
                "login" => result.scope.login_epoch += 1,
                _ => {}
            }
            if case != "gone" {
                result.rows.push(BtPresentedRow::Device(candidate));
            }
            if case == "duplicate" {
                result.rows.push(BtPresentedRow::Device(new.clone()));
            }
            let events = match case {
                "pointer_down" => vec![egui::Event::PointerButton {
                    pos: pos2(20.0, 20.0), button: egui::PointerButton::Primary,
                    pressed: true, modifiers: egui::Modifiers::NONE,
                }],
                "pointer_gone" => vec![egui::Event::PointerGone],
                _ => vec![],
            };
            paint(&mut bp, &mut textures, result, (case == "direction").then_some(Dir::Down),
                  case == "press", case != "unfocused", events);
            let expected = if case == "same" { new.id() } else { bt_forget_refresh_origin() };
            assert_eq!(bp.focus.current, Some(expected), "{case}");
            assert_eq!(bp.settings.last_focus, Some(expected), "{case}");
            assert!(!bp.focus.controller_press_on(expected), "{case}");
        }
    }

    #[test]
    fn w52_bluetooth_forget_focus_rebounds_only_to_the_same_paired_object() {
        const MAC: &str = "AA:BB:CC:DD:EE:FF";
        let at = Instant::now();
        let next = at + Duration::from_millis(1);
        let old = bt_forget_device(&fixture(at), MAC, at).unwrap();
        let mut disconnected = fixture(next);
        disconnected.devices[0].connected = false;
        disconnected.witnesses[0].connected = false;
        let new = bt_forget_device(&disconnected, MAC, next).unwrap();
        assert_ne!(old.id(), new.id());
        assert!(!old.row.matches(Some(&(next, disconnected.clone())), next, BT_FORGET_TTL));
        assert!(new.row.matches(Some(&(next, disconnected)), next, BT_FORGET_TTL));

        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        for waiting in [false, true] {
            for case in ["same", "gone", "duplicate", "replacement", "new_controller",
                         "no_pair", "old_sample", "other_login", "navigation", "press"] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                restore_modal_origin(&mut bp, old.id());
                let mut paint = |bp: &mut BigPicture, visit: BtPresentedVisit, pending, dir, press| {
                    let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                        bp.focus.begin(ui, dir, press);
                        publish_bluetooth_rows(bp, &ctx, visit.clone(), pending);
                    });
                    textures.finish(&mut output);
                };
                paint(&mut bp, BtPresentedVisit { scope, rows: vec![BtPresentedRow::Forget(old.clone())] },
                    false, None, false);
                if waiting {
                    paint(&mut bp, BtPresentedVisit { scope, rows: vec![] }, true, None, false);
                    assert_eq!(bp.focus.current, Some(bt_forget_refresh_origin()));
                }

                let mut neighbor = new.clone(); // Identical display name, different exact object.
                neighbor.row.target.mac = "AA:BB:CC:DD:EE:00".into();
                neighbor.row.target.path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_00".into();
                let mut visit = BtPresentedVisit { scope, rows: vec![BtPresentedRow::Forget(neighbor)] };
                let mut candidate = new.clone();
                match case {
                    "replacement" => candidate.row.target.path.push_str("_replaced"),
                    "new_controller" => candidate.row.controller = Some((9, "hci0".into())),
                    "no_pair" => candidate.row.target.paired = false,
                    "old_sample" => candidate.row.observed_at = at,
                    "other_login" => visit.scope.login_epoch += 1,
                    _ => {}
                }
                if case != "gone" {
                    visit.rows.insert(0, BtPresentedRow::Forget(candidate));
                }
                if case == "duplicate" {
                    visit.rows.push(BtPresentedRow::Forget(new.clone()));
                }
                paint(&mut bp, visit, false, (case == "navigation").then_some(Dir::Down),
                    case == "press");
                let expected = if case == "same" { new.id() } else { bt_forget_refresh_origin() };
                assert_eq!(bp.focus.current, Some(expected), "{waiting} {case}");
                assert!(!bp.focus.controller_press_on(new.id()), "{waiting} {case}");
            }
        }
    }

    #[test]
    fn w52_m13k_bluetooth_unchanged_verb_rejects_old_or_conflicting_publication() {
        let at = Instant::now();
        let later = at + Duration::from_millis(1);
        let mac = "AA:BB:CC:DD:EE:FF";
        let current = bt_forget_device(&fixture(at), mac, at).unwrap();
        let older_at = at - Duration::from_millis(1);
        let older = bt_forget_device(&fixture(older_at), mac, older_at).unwrap();
        let fresh = bt_forget_device(&fixture(later), mac, later).unwrap();
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        for forget in [false, true] {
            let row = |device: BtForgetDevice| if forget {
                BtPresentedRow::Forget(device)
            } else {
                BtPresentedRow::Device(device.row)
            };
            let origin = row(current.clone());
            let old = BtPresentedVisit { scope, rows: vec![origin.clone()] };
            let eligible = row(fresh.clone());
            let mut conflicting = fresh.clone();
            conflicting.row.target.owner.push('9');
            for (rows, expected) in [
                (vec![origin.clone()], origin.id()),
                (vec![eligible.clone()], eligible.id()),
                (vec![row(older.clone())], bt_forget_refresh_origin()),
                (vec![eligible.clone(), row(conflicting)], bt_forget_refresh_origin()),
            ] {
                let new = BtPresentedVisit { scope, rows };
                assert_eq!(bluetooth_focus_destination(origin.id(), &old, &new), Some(expected));
            }
        }
    }

    #[test]
    fn w52_bluetooth_forget_review_wraps_title_but_retains_address_and_action_hits() {
        let title = "Forget · 合成控制器 A Long Display Name Для устройства sans lien";
        let address = "02:00:00:00:00:42";
        let labels = ["Annuler", "Dieses Gerät vergessen"];
        // Original bare-context matrix remains intact (fontless glyph
        // rounding is a useful adversarial layout). Add the actual bundled
        // default Heavy and Balanced faces, no system font scan or user data.
        for bundled in 0..=2 {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if bundled != 0 {
                let mut fonts = egui::FontDefinitions::default();
                let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                let (body, semibold): (&[u8], &[u8]) = if bundled == 1 {
                    (include_bytes!("../../../../../crates/ui/assets/fonts/Geist-Bold.ttf"),
                     include_bytes!("../../../../../crates/ui/assets/fonts/Geist-ExtraBold.ttf"))
                } else {
                    (include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"),
                     include_bytes!("../../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf"))
                };
                let body_name = "bt-review-fixture-body".to_owned();
                let bold_name = "bt-review-fixture-semibold".to_owned();
                fonts.font_data.insert(body_name.clone(), std::sync::Arc::new(egui::FontData::from_static(body)));
                fonts.font_data.insert(bold_name.clone(), std::sync::Arc::new(egui::FontData::from_static(semibold)));
                fonts.families.insert(egui::FontFamily::Proportional,
                    std::iter::once(body_name).chain(fallback.iter().cloned()).collect());
                fonts.families.insert(w::font_semibold(19.0).family,
                    std::iter::once(bold_name).chain(fallback).collect());
                ctx.set_fonts(fonts);
            }
            let mut saw_wrapped = false;
            for (viewport, unit) in [(vec2(250.0, 200.0), 1.5), (vec2(340.0, 260.0), 1.42),
                                     (vec2(760.0, 440.0), 1.0)] {
                for factor in [0.85, 1.0, 1.25, 1.5] {
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, viewport);
                    let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        if bundled != 0 {
                            // Prove the named family uses actual bundled glyphs,
                            // rather than only measuring fontless tofu boxes.
                            assert!(ui.painter().fonts_mut(|fonts|
                                fonts.has_glyph(&w::font_semibold(19.0), 'G')));
                        }
                        let r = bt_forget_review_layout(ui.painter(), screen, unit, factor, title, address, labels);
                        assert!(screen.contains_rect(r.card));
                        assert!(r.card.contains_rect(r.title_box) && r.card.contains_rect(r.address_box));
                        assert!(r.title_box.bottom() < r.address_box.top());
                        assert!(!r.buttons[0].intersects(r.buttons[1]));
                        for (i, rect) in r.buttons.into_iter().enumerate() {
                            assert!(r.card.contains_rect(rect) && rect.top() > r.address_box.bottom());
                            assert!(rect.height() >= 44.0);
                            let g = &r.labels[i];
                            assert_eq!(g.job.text, labels[i]);
                            assert!(!g.elided && g.size().x <= rect.width() && g.size().y <= rect.height(),
                                "font fixture {bundled}, viewport {viewport:?}, scale {unit}/{factor}, action {i}: {:?} vs {:?}", g.size(), rect.size());
                        }
                        assert_eq!(r.address.job.text, address);
                        assert!(!r.address.elided && r.address.size().x <= r.address_box.width());
                        saw_wrapped |= r.title.rows.len() > 1;
                    });
                    textures.finish(&mut frame);
                }
            }
            assert!(saw_wrapped);
        }
    }

    #[test]
    fn w45_bluetooth_reordered_same_target_and_rail_anchor_do_not_use_name_or_index() {
        let at = Instant::now();
        let mut snap = fixture(at);
        let mac = "AA:BB:CC:DD:EE:FF";
        let original = bt_forget_device(&snap, mac, at).unwrap();
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        let old = BtPresentedVisit { scope, rows: vec![
            BtPresentedRow::Device(original.row.clone()), BtPresentedRow::Forget(original.clone()),
        ] };
        let next = at + Duration::from_millis(1);
        snap.sampled_at = Some(next);
        // A newly observed display category is neither a new device nor an
        // authorization change; exact object identity still remaps the focus.
        snap.devices[0].kind = bluez_manager::BluetoothDeviceKind::Controller;
        let refreshed = bt_forget_device(&snap, mac, next).unwrap();
        let current = BtPresentedVisit { scope, rows: vec![
            BtPresentedRow::Forget(refreshed.clone()), BtPresentedRow::Device(refreshed.row.clone()),
        ] };
        assert_ne!(original.row.id(), refreshed.row.id());
        assert_eq!(bluetooth_focus_destination(original.row.id(), &old, &current), Some(refreshed.row.id()));
        assert_eq!(bluetooth_focus_destination(original.id(), &old, &current), Some(refreshed.id()));
        let mut other = refreshed.clone();
        other.row.target.path.push_str("_replacement");
        assert_eq!(refreshed.name, other.name);
        let removed = BtPresentedVisit { scope, rows: vec![BtPresentedRow::Forget(other)] };
        assert_eq!(bluetooth_focus_destination(original.id(), &old, &removed), Some(bt_forget_refresh_origin()));
        let different_login = BtPresentedVisit {
            scope: RadioSettingsVisit { login_epoch: scope.login_epoch + 1, ..scope }, rows: current.rows,
        };
        assert_eq!(bluetooth_focus_destination(original.id(), &old, &different_login), Some(bt_forget_refresh_origin()));
    }

    #[test]
    fn m26o_expired_forget_retires_input_without_retargeting_a_different_owner() {
        let at = Instant::now();
        let mac = "AA:BB:CC:DD:EE:FF";
        for case in ["missing", "expired", "same_name_replacement", "new_page", "new_login"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(BLUETOOTH, 0.0);
            let scope = RadioSettingsVisit {
                page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
                owner: Some(7), login_epoch: 2, online: true,
            };
            let device = bt_forget_device(&fixture(at), mac, at).unwrap();
            let review = BtForgetConfirm {
                generation: at, scope, origin: device.id(), device,
                input: BtForgetInput::default(), cancelled: false,
            };
            let mut current = scope;
            if case == "new_page" {
                bp.page_focus_epoch += 1;
                current.page_epoch = bp.page_focus_epoch;
            }
            if case == "new_login" { current.login_epoch += 1; }
            let mut snapshot = fixture(at);
            if case == "missing" {
                snapshot.devices.clear();
                snapshot.witnesses.clear();
            }
            if case == "same_name_replacement" {
                snapshot.witnesses[0].owner.push('9');
            }
            let now = if case == "expired" { at + BT_FORGET_TTL } else { at };
            assert!(!review.same_generation(Some(&(at, snapshot)), current, now), "{case}");

            let focus = Id::unique("m26o-bt-visible-owner");
            restore_modal_origin(&mut bp, focus);
            bp.settings.last_row_index = Some(7);
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, true);
                review.retire(&mut bp, current);
                assert!(!bp.focus.take_press(), "{case}: must consume the stale review press");
            });
            textures.finish(&mut out);
            let owned = !matches!(case, "new_page" | "new_login");
            let expected = if owned { bt_forget_refresh_origin() } else { focus };
            assert_eq!(bp.focus.current, Some(expected), "{case}");
            assert_eq!(bp.settings.last_focus, Some(expected), "{case}");
            assert_eq!(bp.settings.last_row_index, if owned { None } else { Some(7) }, "{case}");
        }
    }

    #[test]
    fn w25_forget_first_gesture_cannot_confirm_and_ticket_consumed_once() {
        let mut input = BtForgetInput::default();
        assert!(!input.confirm(true, true, false, false, false, true, false));
        assert!(!input.confirm(true, true, false, false, false, true, false));
        assert!(input.confirm(true, true, false, false, false, true, false));
        let mut input = BtForgetInput::default();
        assert!(!input.confirm(false, false, true, true, false, true, false));
        assert!(!input.confirm(false, false, false, false, true, true, true));
        assert!(!input.confirm(false, false, false, false, false, true, false));
        assert!(!input.confirm(false, false, true, true, false, true, false));
        assert!(input.confirm(true, false, false, false, true, true, true));
        let now = Instant::now();
        let mut ticket = Some(bt_forget_device(&fixture(now), "AA:BB:CC:DD:EE:FF", now).unwrap());
        let cmd = ticket.take().map(|d| bluez_manager::build_remove_forget_cmd(&d.row.target.mac).unwrap());
        assert!(matches!(cmd, Some(c) if c.args == ["remove", "AA:BB:CC:DD:EE:FF"]));
        assert!(ticket.take().is_none());
    }

    #[test]
    fn m29u_passive_bt_rx_probe_does_not_block_bt_forget_scope_while_write_locks_still_block() {
        let at = Instant::now();
        let snap = fixture(at);
        let mac = "AA:BB:CC:DD:EE:FF";
        let device = bt_forget_device(&snap, mac, at).unwrap();
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        bp.settings.bt_cache = Some((at, snap.clone()));

        // Simulate the 6-second passive read-only bt_rx probe in flight while
        // BT_JOB, bt_scan, and bt_pair_session are all idle.
        let (_tx, rx) = std::sync::mpsc::channel();
        bp.settings.bt_rx = Some(rx);
        assert!(
            bt_forget_scope_ready(&bp, false, false, true, egui::ViewportId::ROOT, true),
            "passive read-only bt_rx poll must not block opening or keeping the Forget modal"
        );

        let scope = RadioSettingsVisit {
            page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true,
        };
        let modal = BtForgetConfirm {
            generation: at, origin: device.id(), device, scope, input: BtForgetInput::default(),
            cancelled: false,
        };
        assert!(modal.same_generation(bp.settings.bt_cache.as_ref(), scope, at));
        assert!(!modal.same_generation(bp.settings.bt_cache.as_ref(), scope, at + BT_FORGET_TTL));
        assert!(!modal.same_generation(Some(&(at + Duration::from_millis(1), snap)), scope, at + Duration::from_millis(1)));

        // Real write lock / scan / focus loss must still block.
        assert!(!bt_forget_scope_ready(&bp, false, false, true, egui::ViewportId::ROOT, false));
        assert!(!bt_forget_scope_ready(&bp, false, false, false, egui::ViewportId::ROOT, true));
        assert!(!bt_forget_scope_ready(&bp, true, false, true, egui::ViewportId::ROOT, true));
        bp.settings.bt_scan = Some(bluez_manager::BluetoothScanSession::new_default());
        assert!(!bt_forget_scope_ready(&bp, false, false, true, egui::ViewportId::ROOT, true));
        bp.settings.bt_scan = None;
        #[cfg(target_os = "linux")]
        {
            assert!(bt_forget_writer_available());
            let _held = BT_JOB.try_lock().unwrap();
            assert!(!bt_forget_writer_available());
        }
    }

    #[test]
    fn w53_bt_forget_cancel_parks_same_object_across_multiframe_refresh_and_link_change() {
        const MAC_A: &str = "AA:BB:CC:DD:EE:01";
        const MAC_B: &str = "AA:BB:CC:DD:EE:02";
        let twin_snapshot = |at: Instant, b_present: bool, b_paired: bool, b_connected: bool, b_owner: &str| {
            let mut devices = vec![bluez_manager::BluetoothDeviceInfo {
                mac: MAC_A.into(),
                name: "DualSense".into(),
                kind: bluez_manager::BluetoothDeviceKind::Controller,
                paired: true,
                connected: true,
                rssi: None,
                battery_pct: Some(80),
            }];
            let mut witnesses = vec![bluez_manager::BtDeviceWitness {
                owner: ":1.7".into(),
                adapter: "hci0".into(),
                adapter_address: "00:11:22:33:44:55".into(),
                path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01".into(),
                mac: MAC_A.into(),
                address_type: "public".into(),
                paired: true,
                connected: true,
            }];
            if b_present {
                devices.push(bluez_manager::BluetoothDeviceInfo {
                    mac: MAC_B.into(),
                    name: "DualSense".into(),
                    kind: bluez_manager::BluetoothDeviceKind::Controller,
                    paired: b_paired,
                    connected: b_connected,
                    rssi: None,
                    battery_pct: b_connected.then_some(65),
                });
                witnesses.push(bluez_manager::BtDeviceWitness {
                    owner: b_owner.into(),
                    adapter: "hci0".into(),
                    adapter_address: "00:11:22:33:44:55".into(),
                    path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02".into(),
                    mac: MAC_B.into(),
                    address_type: "public".into(),
                    paired: b_paired,
                    connected: b_connected,
                });
            }
            BluetoothProbeSnapshot {
                available: true,
                adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
                devices,
                rfkill: vec![],
                sampled_at: Some(at),
                witnesses,
                device_readout: None,
                ..Default::default()
            }
        };

        let at = Instant::now();
        let next = at + Duration::from_millis(1);
        let refresh = bt_forget_refresh_origin();

        for case in [
            "esc_waiting_link_flip",
            "esc_direct_link_flip",
            "back_b_expired_cache_waiting",
            "gone_only_twin_remains",
            "replaced_witness",
            "unpaired",
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(BLUETOOTH, 0.0);
            let scope = RadioSettingsVisit {
                page_epoch: bp.page_focus_epoch,
                viewport: egui::ViewportId::ROOT,
                owner: Some(7),
                login_epoch: 2,
                online: true,
            };

            let mut snap0 = twin_snapshot(at, true, true, true, ":1.7");
            snap0.presented_identities = observe_bt_identities(&ctx, scope, Some(1), &snap0, Some(at));
            let old_a = bt_forget_device(&snap0, MAC_A, at).unwrap();
            let old_b = bt_forget_device(&snap0, MAC_B, at).unwrap();
            assert_eq!(old_a.name, "#1 · DualSense", "{case}");
            assert_eq!(old_b.name, "#2 · DualSense", "{case}");

            let dev_a0 = BtRowTicket::capture(&snap0, MAC_A, at).unwrap();
            let dev_b0 = BtRowTicket::capture(&snap0, MAC_B, at).unwrap();
            bp.settings.bt_cache = Some((at, snap0));
            restore_modal_origin(&mut bp, old_b.id());

            // Frame 0: initial bluetooth_rows publication with both same-name controllers.
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                publish_bluetooth_rows(&mut bp, &ctx, BtPresentedVisit {
                    scope,
                    rows: vec![
                        BtPresentedRow::Device(dev_a0.clone()),
                        BtPresentedRow::Forget(old_a.clone()),
                        BtPresentedRow::Device(dev_b0.clone()),
                        BtPresentedRow::Forget(old_b.clone()),
                    ],
                }, false);
            });
            textures.finish(&mut out);

            // Open Forget confirmation on #2 · DualSense and hold the modal open for 3 frames
            // (bluetooth_rows is skipped while modal is open, advancing cumulative_frame_nr by 3).
            let modal = BtForgetConfirm {
                device: old_b.clone(),
                generation: at,
                scope,
                origin: old_b.id(),
                input: BtForgetInput::default(),
                cancelled: false,
            };
            bp.settings.bt_forget_confirm = Some(modal);
            for _ in 0..3 {
                let mut modal_out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                });
                textures.finish(&mut modal_out);
            }

            // Build refreshed snapshot after link-state flip or disappearance/replacement.
            let (b_present, b_paired, b_connected, b_owner) = match case {
                "gone_only_twin_remains" => (false, false, false, ":1.7"),
                "replaced_witness" => (true, true, false, ":1.9"),
                "unpaired" => (true, false, false, ":1.7"),
                _ => (true, true, false, ":1.7"),
            };
            let mut snap1 = twin_snapshot(next, b_present, b_paired, b_connected, b_owner);
            snap1.presented_identities = observe_bt_identities(&ctx, scope, Some(1), &snap1, Some(next));
            let dev_a1 = BtRowTicket::capture(&snap1, MAC_A, next).unwrap();
            let new_a = bt_forget_device(&snap1, MAC_A, next).unwrap();
            let dev_b1 = b_present.then(|| BtRowTicket::capture(&snap1, MAC_B, next).unwrap());
            let new_b = (b_present && b_paired).then(|| bt_forget_device(&snap1, MAC_B, next).unwrap());
            if let Some(ref nb) = new_b {
                assert_ne!(old_b.id(), nb.id(), "{case}");
                assert_ne!(new_a.id(), nb.id(), "{case}");
            }

            let mut refreshed_rows = vec![
                BtPresentedRow::Device(dev_a1),
                BtPresentedRow::Forget(new_a.clone()),
            ];
            if let Some(db) = dev_b1 {
                refreshed_rows.push(BtPresentedRow::Device(db));
            }
            if let Some(ref nb) = new_b {
                refreshed_rows.push(BtPresentedRow::Forget(nb.clone()));
            }

            if case == "back_b_expired_cache_waiting" {
                // Cache expires before B is pressed; cancel_pair_back defers parking to next ROOT paint.
                bp.settings.bt_cache = None;
                assert!(cancel_pair_back(&mut bp), "{case}: B cancels Forget modal");
                assert!(cancel_pair_back(&mut bp), "{case}: duplicate B before paint cannot pop Settings");
                assert!(bp.settings.bt_forget_confirm.as_ref().is_some_and(|m| m.cancelled), "{case}");
                let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    let cancelled = bp.settings.bt_forget_confirm.take().unwrap();
                    assert!(restore_closed_bt_forget(&mut bp, &ctx, &cancelled, scope, next), "{case}");
                    publish_bluetooth_rows(&mut bp, &ctx, BtPresentedVisit { scope, rows: vec![] }, true);
                });
                textures.finish(&mut out);
                assert_eq!(bp.focus.current, Some(refresh), "{case}: parked on Refresh while waiting");
            } else {
                // Cancel / Esc inside show_bt_forget_modal refreshes BtPublication.frame and parks Forget.
                let mut cancel_out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    let closed = bp.settings.bt_forget_confirm.take().unwrap();
                    assert!(restore_closed_bt_forget(&mut bp, &ctx, &closed, scope, at), "{case}");
                });
                textures.finish(&mut cancel_out);
                if case != "esc_direct_link_flip" {
                    // Cache expires on the next frame -> waiting = true parks on Refresh.
                    bp.settings.bt_cache = None;
                    let mut wait_out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                        bp.focus.begin(ui, None, false);
                        publish_bluetooth_rows(&mut bp, &ctx, BtPresentedVisit { scope, rows: vec![] }, true);
                    });
                    textures.finish(&mut wait_out);
                    assert_eq!(bp.focus.current, Some(refresh), "{case}: parked on Refresh while waiting");
                }
            }

            // Fresh inventory publication arrives.
            bp.settings.bt_cache = Some((next, snap1));
            let mut final_out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                publish_bluetooth_rows(&mut bp, &ctx, BtPresentedVisit { scope, rows: refreshed_rows.clone() }, false);
            });
            textures.finish(&mut final_out);

            let expected = match case {
                "esc_waiting_link_flip" | "esc_direct_link_flip" | "back_b_expired_cache_waiting" =>
                    new_b.as_ref().unwrap().id(),
                _ => refresh,
            };
            assert_eq!(bp.focus.current, Some(expected), "{case}");
            assert_eq!(bp.settings.last_focus, Some(expected), "{case}");
            assert_ne!(bp.focus.current, Some(new_a.id()), "{case}: must never land on same-name twin #1");
        }
    }
}

fn bluetooth_quiet_off(snapshot: Option<&BluetoothProbeSnapshot>, operation_active: bool) -> bool {
    !operation_active && snapshot.is_some_and(|snap| {
        snap.available && !snap.adapter.powered && !bt_radio_blocked(snap)
            && bluez_manager::find_bluetooth_rfkill(&snap.rfkill)
                .is_some_and(|radio| !radio.hard_blocked && !radio.soft_blocked)
    })
}

/// The renderer receives the resulting actual rows, not a cache guess.
/// This narrow shape is intentionally fail-open for the overview whenever
/// an exceptional/unknown row, additional control, or unavailable power exists.
pub(super) fn bluetooth_quiet_off_rows(rows: &[Row]) -> bool {
    matches!(rows, [
        Row::Toggle { key: power, note, on: false, enabled: true, .. },
        Row::Toggle { key: show, enabled: false, .. },
        Row::Button { key: refresh, .. },
    ] if power == "bt-power" && note.is_empty() && show == "bt-show-all" && refresh == BT_REFRESH_KEY)
}

fn retire_hidden_bluetooth_overview_focus(bp: &mut BigPicture) {
    // The overview is omitted on normal off. Focus may have been on it
    // before the fresh receipt or after Back. Consume only its stale press
    // and move to the already existing Refresh recovery row.
    let previous = bluetooth_overview::entry_id();
    let refresh = bt_forget_refresh_origin();
    if bp.settings.last_focus == Some(previous) {
        bp.settings.last_focus = Some(refresh);
        bp.settings.last_row_index = None;
    }
    if bp.focus.current == Some(previous) {
        bp.focus.take_press();
        bp.settings.last_row_index = None;
        bp.settings.rows_paused = None;
        bp.settings.pending_step = None;
        restore_modal_origin(bp, refresh);
    }
}

fn project_bluetooth_recovery_rows(
    rows: &mut Vec<Row>,
    state: BluetoothListState,
    scan: Option<bluez_manager::DiscoveryStatus>,
    quiet_off: bool,
) -> bool {
    if !state.recovery_only() {
        return false;
    }
    use bluez_manager::DiscoveryStatus;
    if !matches!(
        scan,
        Some(DiscoveryStatus::Starting | DiscoveryStatus::Started { .. } | DiscoveryStatus::Stopping)
    ) {
        rows.retain(|row| !matches!(row, Row::Button { key, .. } if key == BT_SCAN_KEY));
    }
    // Keep the ordinary read-only Refresh and its stable focus ID. An
    // existing discovery handle may still be cancelled while unavailable.
    // Only a known, uncontested and controllable Off repeats the power switch;
    // preserve all other reasons as well as any active scan cancellation.
    if !(state == BluetoothListState::Off && quiet_off && scan.is_none()) {
        push_bluetooth_empty(rows, state);
    }
    true
}

fn bluetooth_refresh_row() -> Row {
    Row::Button {
        key: BT_REFRESH_KEY.into(),
        icon: icons::REFRESH,
        label: bluetooth_refresh_label().into(),
        danger: false,
        checked: false,
        act: act(|bp, f, ctx| {
            bp.settings.bt_forget_confirm = None;
            bp.settings.bt_cache = None;
            if bp.settings.bt_rx.is_none() {
                bp.settings.bt_rx = Some(start_bluetooth_probe(f, ctx.clone()));
            }
        }),
    }
}

const RADIO_FAILURE_PREFIX: &str = "radio-failure:";

fn radio_failure_row(owner: &str, label: &str) -> Row {
    Row::Info {
        label: label.into(),
        value: format!("{RADIO_FAILURE_PREFIX}{owner}"),
    }
}

pub(super) fn radio_failure_owner(key: &str) -> Option<&str> {
    key.strip_prefix(RADIO_FAILURE_PREFIX)
}

pub(super) fn bluetooth_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let scope = RadioSettingsVisit::current(bp, f, ctx);
    let body_visit = observe_bt_device_visit(bp, f, ctx, scope);
    refresh_after_bt_device_terminal(bp, ctx, scope, body_visit);
    if let Some((_, snap)) = bp.settings.bt_cache.as_mut() {
        snap.device_readout = None; // Raw inventory remains unchanged.
    }
    if drain_receipts(f, &BT_RECEIPTS) {
        bp.settings.bt_forget_confirm = None;
        bp.settings.bt_cache = None;
        bp.settings.bt_rx = None; // Discard snapshots queued before the action completed.
    }
    ctx.request_repaint_after(Duration::from_secs(2));
    let now = Instant::now();
    use bluez_manager::DiscoveryStatus;
    let mut scan = bp.settings.bt_scan.as_ref().map(|s| s.status_at(now));
    let (scan_start_failure, scan_feedback_left) = {
        let worker = bp.settings.bt_scan.as_ref().map(|session| session.worker());
        // Observe the exact admitted worker before its terminal branch retires
        // the handle. Ordinary inventory is not a discovery receipt.
        observe_bt_scan_feedback(ctx, scope, body_visit, worker.as_ref(), scan, now)
            .map_or((None, None), |(reason, left)| (Some(reason), Some(left)))
    };
    if let Some(left) = scan_feedback_left { ctx.request_repaint_after(left); }
    if let Some(DiscoveryStatus::Terminal(outcome)) = scan {
        // This is the result of the currently held generation only. Drop any
        // snapshots queued before its terminal event, never after other scans.
        bp.settings.bt_forget_confirm = None;
        bp.settings.bt_scan = None;
        bp.settings.bt_cache = None;
        bp.settings.bt_rx = None;
        if let Some(msg) = scan_notice(outcome) {
            f.actions.push(Action::Toast(msg));
        }
        scan = None;
    }
    let scan_remaining = match scan {
        Some(DiscoveryStatus::Started { deadline, .. }) => {
            let left = deadline.saturating_duration_since(now);
            let ns = left.subsec_nanos();
            ctx.request_repaint_after(if ns == 0 { Duration::from_secs(1) } else { Duration::from_nanos(ns.into()) });
            Some(left.as_secs() + u64::from(ns != 0))
        }
        _ => None,
    };
    let _ = drain_bluetooth_probe(&mut bp.settings, || now.max(Instant::now()));
    let poll_ttl = if scan_remaining.is_some() {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(6)
    };
    // A returned/new visit cannot inherit the old transaction's display or
    // result. Its first independent ordinary inventory read may nevertheless
    // need to postdate that shared worker, before it may send a fresh request.
    let post_terminal_probe = current_bt_device_attempt(ctx).is_some_and(|attempt| {
        matches!(attempt.phase(), BtDevicePhase::Terminal { at, .. }
            if bp.settings.bt_cache.as_ref().is_none_or(|(sample, _)| *sample <= at))
    });
    if bp.settings.bt_rx.is_none()
        && (post_terminal_probe || bp.settings.bt_cache.as_ref().is_none_or(|(at, _)| at.elapsed() > poll_ttl))
    {
        bp.settings.bt_rx = Some(start_bluetooth_probe(f, ctx.clone()));
    }
    let publication = bp.settings.bt_cache.as_ref().filter(|(at, _)|
        Instant::now().checked_duration_since(*at).is_some_and(|age| age <= poll_ttl));
    let known_snapshot = publication.is_some();
    let waiting = !known_snapshot && bp.settings.bt_rx.is_some();
    let sample_at = publication.map(|(at, _)| *at);
    let mut snap = publication.map(|(_, s)| s.clone()).unwrap_or_default();
    snap.presented_identities = observe_bt_identities(ctx, scope, body_visit, &snap, sample_at);
    if let Some((at, cached)) = bp.settings.bt_cache.as_mut() {
        if Some(*at) == sample_at { cached.presented_identities = snap.presented_identities.clone(); }
    }
    let rfkill_for_toggle = snap.rfkill.clone();
    let adapter = snap.adapter;
    let scan_label = match (scan, scan_remaining) {
        (_, Some(rem)) => format!("{} ({rem}s)", t!("Stop scanning")),
        (Some(DiscoveryStatus::Starting), _) => steam_system_text("Cancel Bluetooth scan request",
            "Annuler la demande de recherche Bluetooth", "Cancelar solicitud de búsqueda Bluetooth",
            "Отменить запуск поиска Bluetooth", "取消蓝牙扫描请求").into(),
        (Some(DiscoveryStatus::Stopping), _) => steam_system_text("Stopping Bluetooth scan…",
            "Arrêt de la recherche Bluetooth…", "Deteniendo la búsqueda Bluetooth…",
            "Остановка поиска Bluetooth…", "正在停止蓝牙扫描…").into(),
        _ => t!("Scan for devices").to_string(),
    };
    let steam_launcher = bp.is_steam_skin() && !bp.in_game();
    let show_devices = egui::Id::new("bp-show-all-bluetooth-devices");
    let show_all = ctx.data(|d| d.get_temp::<bool>(show_devices)).unwrap_or(false);
    let actual_show_all = !steam_launcher || show_all;
    let list_state = bluetooth_list_state(known_snapshot.then_some(&snap), actual_show_all, scan);
    let recovery_only = steam_launcher && list_state.recovery_only();
    let observed_radio = bluez_manager::find_bluetooth_rfkill(&snap.rfkill);
    let can_power = observed_radio.is_some_and(|r| !r.hard_blocked)
        && (snap.available || observed_radio.is_some_and(|r| r.soft_blocked));
    let attempt = current_bt_device_attempt(ctx);
    if let Some(attempt) = attempt.as_ref()
        && body_visit == Some(attempt.visit) && scope == attempt.scope
        && let BtDevicePhase::Terminal { at, .. } = attempt.phase()
        && let Some(expires_in) = bt_device_feedback_remaining(at, now.max(Instant::now()))
    {
        ctx.request_repaint_after(expires_in);
    }
    let scan_handle = bp.settings.bt_scan.as_ref().map(|session| session.worker());
    let scan_key = if scan_handle.is_some() { BT_SCAN_STOP_KEY } else { BT_SCAN_KEY };
    let quiet_off = steam_launcher && bluetooth_quiet_off(known_snapshot.then_some(&snap),
        scan_handle.is_some() || bp.settings.bt_pair_session.as_ref().is_some_and(|session| session.active())
            || bp.settings.bt_forget_confirm.is_some());
    let scan_origin = snap.scan_origin();
    let can_scan = known_snapshot && scan_origin.is_some();
    let mut visit = BtPresentedVisit { scope, rows: Vec::new() };
    let mut out = vec![
        toggle_enabled(
            "bt-power",
            t!("Bluetooth"),
            if !known_snapshot {
                t!("Unknown")
            } else if adapter.hard_blocked {
                t!("Bluetooth adapter is hard-blocked.")
            } else if bluez_manager::find_bluetooth_rfkill(&snap.rfkill).is_some_and(|e| e.soft_blocked) {
                t!("Bluetooth is soft-blocked; turn it on to unblock this controller.")
            } else if !snap.available {
                bluetooth_empty_text(list_state).unwrap_or(t!("Bluetooth unavailable"))
            } else if quiet_off {
                ""
            } else {
                t!("SSH-safe Bluetooth radio control (hci* only; Wi-Fi is never touched).")
            },
            adapter.powered, can_power,
            act(move |bp, f, ctx| {
                if !can_power || !radio_settings_action(bp, f, ctx, BLUETOOTH, scope)
                    || !bp.settings.bt_cache.as_ref().is_some_and(|(at, _)| Some(*at) == sample_at)
                {
                    return;
                }
                bp.settings.bt_forget_confirm = None;
                if adapter.powered {
                    bp.settings.bt_scan = None;
                }
                match bluez_manager::build_set_adapter_power_cmds(!adapter.powered, &rfkill_for_toggle) {
                    Ok(cmds) => spawn_safe_bt_cmds(f, ctx.clone(), cmds, rfkill_for_toggle),
                    Err(err) => f.actions.push(Action::Toast(err.to_string())),
                }
            }),
        ),
        if !recovery_only && scan.is_none() && !can_scan { Row::Info { label: scan_label, value: t!("Unavailable").into() } } else { Row::Button {
            key: scan_key.into(),
            icon: icons::SEARCH,
            label: scan_label,
            danger: false,
            checked: scan_remaining.is_some(),
            act: act(move |bp, f, ctx| {
                if !radio_settings_action(bp, f, ctx, BLUETOOTH, scope) {
                    return;
                }
                bp.settings.bt_forget_confirm = None;
                match (&scan_handle, bp.settings.bt_scan.as_ref()) {
                    (Some(rendered), Some(current))
                        if std::sync::Arc::ptr_eq(rendered, &current.worker()) =>
                    {
                        // Only the presented generation can be cancelled.
                        current.stop();
                    }
                    (None, None) if can_scan && !recovery_only => {
                        let Some(origin) = current_scan_click(sample_at, scan_origin, bp.settings.bt_cache.as_ref()) else { return; };
                        let session = bluez_manager::BluetoothScanSession::new_default();
                        let worker = session.worker();
                        begin_bt_scan_feedback(ctx, scope, body_visit, &worker);
                        bp.settings.bt_scan = Some(session);
                        start_bluetooth_scan(f, ctx.clone(), worker, origin);
                    }
                    _ => return,
                }
                ctx.request_repaint();
            }),
        } },
        bluetooth_refresh_row(),
    ];
    // Both placements use the same paint-time clock, after consuming any
    // newly published inventory. A fresh probe may postdate the frame start.
    let feedback_now = Instant::now().max(now);
    let detached = bt_detached_feedback_row(
        attempt.as_deref(), scope, body_visit, &snap, actual_show_all, feedback_now, poll_ttl,
    );
    let scan_failure = bt_scan_failure_row(list_state, scan_start_failure, i18n::language());
    if steam_launcher {
        out.insert(1, toggle_enabled("bt-show-all", t!("Show all devices"), "", show_all,
            snap.available && adapter.powered && !bt_radio_blocked(&snap), act(move |_, _, ctx| {
                let current = ctx.data(|d| d.get_temp::<bool>(show_devices)).unwrap_or(false);
                if current == show_all {
                    ctx.data_mut(|d| d.insert_temp(show_devices, !show_all));
                    ctx.request_repaint();
                }
            })));
        if project_bluetooth_recovery_rows(&mut out, list_state, scan, quiet_off) {
            out.extend(scan_failure);
            out.extend(detached);
            if bluetooth_quiet_off_rows(&out) {
                retire_hidden_bluetooth_overview_focus(bp);
            }
            if scan_handle_is_rendered(&out, scan_key) {
                visit.rows.push(BtPresentedRow::Scan(scan_key));
            }
            publish_bluetooth_discovery_rows(bp, ctx, visit, waiting, known_snapshot.then_some(&snap), now.max(Instant::now()));
            return out;
        }
    }
    if scan_handle_is_rendered(&out, scan_key) { visit.rows.push(BtPresentedRow::Scan(scan_key)); }
    push_bt_list_and_scan_feedback(&mut out, list_state, detached, scan_failure);
    if list_state == BluetoothListState::Visible {
        let mut previous_group = None;
        for dev in bt_grouped_devices(&snap.devices, actual_show_all).into_iter().flatten() {
            let group = bt_device_group(dev);
            if previous_group != Some(group) {
                if steam_launcher { out.push(bt_group_heading(group)); }
                previous_group = Some(group);
            }
            let mac = dev.mac.clone();
            let rfkill_copy = snap.rfkill.clone();
            let name = bt_display_name(dev);
            let connected = dev.connected;
            let mode = BtRowAction::for_device(dev.paired, connected);
            let Some((ticket, marker)) = sample_at.and_then(|at| bt_interactive_row(&snap, dev, at)) else {
                out.push(Row::Info { label: name.clone(),
                    value: bt_typed_status(t!("Bluetooth unavailable").into(), dev.kind) });
                continue;
            };
            let pair_name = bt_labelled_name(&name, marker.as_deref());
            let key = ticket.key();
            visit.rows.push(BtPresentedRow::Device(ticket.clone()));
            let own_readout = attempt.as_ref().and_then(|attempt| {
                let body_visit = body_visit?;
                // Failures already have a bounded inline readout owned by the
                // observed device. Do not also cover the list with a stale toast.
                if matches!(attempt.phase(), BtDevicePhase::Terminal { outcome: BtDeviceOutcome::Succeeded, .. })
                    && attempt.expected_state(&ticket)
                    && let Some(notice) = attempt.terminal_notice(scope, body_visit, feedback_now, poll_ttl, &ticket)
                {
                    f.actions.push(Action::Toast(notice.into()));
                }
                attempt.readout(scope, body_visit, feedback_now, poll_ttl, &ticket)
            });
            let pending = own_readout.as_ref().is_some_and(|readout| readout.display.pending());
            // Native Steam device actions use a strict whole-row hit. Give the
            // terminal readback its own scrollable, read-only row, not that hit.
            let failure = if bp.is_steam_skin() {
                own_readout.as_ref().and_then(|readout| readout.display.failure_label())
                    .map(|label| radio_failure_row(&key, label))
            } else {
                None
            };
            let status = own_readout.as_ref().map_or_else(|| mode.label(dev.battery_pct), |readout| {
                if readout.display.pending() { readout.display.label().into() }
                else { format!("{} · {}", readout.display.label(), mode.label(dev.battery_pct)) }
            });
            if let Some(readout) = own_readout {
                if let Some((_, cache)) = bp.settings.bt_cache.as_mut() {
                    cache.device_readout = Some(readout);
                }
            }
            let status_suffix = bt_typed_status(status, dev.kind);
            out.push(Row::Button {
                key,
                icon: if pending { icons::CLOCK } else { bt_device_icon(dev.kind) },
                label: format!("{pair_name} ({status_suffix})"),
                danger: false,
                checked: connected,
                act: act(move |bp, f, ctx| {
                    // A busy row remains a real focus target, but its old
                    // confirm/pointer edge cannot queue another worker.
                    if pending { return; }
                    if current_bt_device_attempt(ctx).as_ref()
                        .is_some_and(|attempt| !attempt.allows_new_request(&ticket)) {
                        f.actions.push(Action::Toast(t!("Another Bluetooth change is pending").into()));
                        return;
                    }
                    bp.settings.bt_forget_confirm = None;
                    if !ticket.matches(bp.settings.bt_cache.as_ref(), Instant::now(), poll_ttl)
                        || !radio_settings_action(bp, f, ctx, BLUETOOTH, scope) || bp.osk_open()
                    {
                        f.actions.push(Action::Toast(t!("Bluetooth unavailable").into()));
                        return;
                    }
                    match mode.commands(&mac) {
                        Ok(list) => {
                            if mode.needs_pair_session() && bp.settings.bt_pair_session.as_ref().is_some_and(|s| s.active()) {
                                f.actions.push(Action::Toast(t!("Another Bluetooth change is pending").into()));
                                return;
                            }
                            let Some(body_visit) = body_visit else { return; };
                            let Some(attempt) = reserve_bt_device_attempt(ctx, scope, body_visit, &ticket) else { return; };
                            ctx.request_repaint();
                            if mode.needs_pair_session() {
                                let session = bluez_manager::BtPairSession::new(mac.clone(), pair_name.clone());
                                bp.settings.bt_pair_origin = Some(
                                    BtPairOrigin::new(ticket.clone(), scope, &session)
                                        .with_pair_name(pair_name)
                                        .with_operation(attempt.operation));
                                bp.settings.bt_pair_session = Some(session.clone());
                                ctx.request_repaint();
                                spawn_bt_job(f, ctx.clone(), list, rfkill_copy, Some(session), None, Some((ticket, poll_ttl, attempt)));
                            } else {
                                spawn_bt_job(f, ctx.clone(), list, rfkill_copy, None, None, Some((ticket, poll_ttl, attempt)));
                            }
                        }
                        Err(err) => f.actions.push(Action::Toast(err.to_string())),
                    }
                }),
            });
            out.extend(failure);
            if dev.paired {
                let label = format!("{} · {}", t!("Forget"), bt_labelled_name(&name, marker.as_deref()));
                if let Some(device) = sample_at.and_then(|at| bt_forget_device(&snap, &dev.mac, at)) {
                    visit.rows.push(BtPresentedRow::Forget(device.clone()));
                    out.push(Row::Button {
                        key: device.key(),
                        icon: icons::TRASH,
                        label,
                        danger: true,
                        checked: false,
                        act: act(move |bp, f, ctx| open_bt_forget(bp, f, ctx, device, scope)),
                    });
                } else {
                    out.push(Row::Info { label, value: t!("Bluetooth unavailable").into() });
                }
            }
        }
    }
    publish_bluetooth_discovery_rows(bp, ctx, visit, waiting, known_snapshot.then_some(&snap), now.max(Instant::now()));
    out
}

// Structured paint fields are derived from the exact action ticket (including
// publication and object witness), never parsed from a user-provided name.
pub(super) struct BtButtonPresentation {
    pub(super) name: String,
    pub(super) action: String,
    pub(super) battery: Option<u8>,
    // Exact visit ordinal is available to the painter even for unique full names.
    pub(super) identity: Option<String>,
    pub(super) mark_full_name: bool,
}

pub(super) fn bluetooth_button_presentation(bp: &BigPicture, key: &str, now: Instant)
    -> Option<BtButtonPresentation>
{
    let (at, snap) = bp.settings.bt_cache.as_ref()?;
    let forget = key.starts_with("bt-forget-");
    if !forget && !key.starts_with("bt-dev-") { return None; }
    let mut matches = snap.devices.iter().filter_map(|dev| {
        let ticket = BtRowTicket::capture(snap, &dev.mac, *at)?;
        if !ticket.fresh(now, BT_FORGET_TTL) { return None; }
        let expected = if forget { format!("bt-forget-{}", ticket.key()) } else { ticket.key() };
        if expected != key || (forget && !dev.paired) { return None; }
        let name = bt_display_name(dev);
        let entry = bt_identity_entry(snap, dev, &ticket)?;
        let identity = entry.map(|entry| format!("#{}", entry.ordinal));
        let mark_full_name = entry.is_some_and(|entry| entry.marked);
        let action = if forget { t!("Forget").to_owned() } else if dev.connected {
            format!("{} · {}", t!("Connected"), ticket.mode.label(None))
        } else if dev.paired {
            format!("{} · {}", t!("Paired"), ticket.mode.label(None))
        } else { ticket.mode.label(None) };
        let action = if forget { action } else {
            let action = snap.device_readout.as_ref().filter(|readout| {
                readout.operation != 0 && readout.visit != 0 && readout.ticket == ticket
                    && readout.scope.page_epoch == bp.page_focus_epoch
                    && readout.scope.viewport == egui::ViewportId::ROOT
                    && matches!(bp.page(), Page::Settings) && bp.settings.section == BLUETOOTH
                    && bp.settings.bluetooth_overview_parent.is_none()
                    && readout.display.pending()
            }).map_or(action, |readout| readout.display.label().into());
            bt_typed_status(action, dev.kind)
        };
        let battery = dev.battery_pct.filter(|pct|
            !forget && !ticket.mode.needs_pair_session() && *pct <= 100);
        Some(BtButtonPresentation { name, action, battery, identity, mark_full_name })
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn scan_handle_is_rendered(rows: &[Row], scan_key: &str) -> bool {
    rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == scan_key))
}

fn radio_settings_visit_live(bp: &BigPicture, f: &Frame, ctx: &egui::Context, section: usize, scope: RadioSettingsVisit) -> bool {
    matches!(bp.page(), Page::Settings) && bp.settings.section == section
        && (section != BLUETOOTH || bp.settings.bluetooth_overview_parent.is_none())
        && ctx.viewport_id() == egui::ViewportId::ROOT && !f.app.exiting
        && RadioSettingsVisit::current(bp, f, ctx) == scope
}

fn radio_settings_action(bp: &BigPicture, f: &Frame, ctx: &egui::Context, section: usize, scope: RadioSettingsVisit) -> bool {
    radio_settings_visit_live(bp, f, ctx, section, scope)
        && crate::bigpicture::handoff::focused(ctx) && !f.app.demo
}

pub(super) fn internet_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let steam_skin = bp.is_steam_skin();
    let steam_launcher = steam_skin && !bp.in_game();
    let mut out = Vec::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wifi_proxy_mode = {
        let hide_host = f.app.demo || f.app.exiting;
        refresh_internet_root_details(
            &mut bp.system,
            &bp.sys_status,
            &mut bp.settings.wifi_scanned_once,
            steam_skin,
            steam_launcher,
            f.app.demo,
            f.app.exiting,
            ctx,
        );
        let scope = RadioSettingsVisit::current(bp, f, ctx);
        restore_connected_wifi_return(bp, scope, steam_launcher && !hide_host);
        reconcile_wifi_inventory(bp, ctx, scope);
        let ctrl = &bp.sys_status.controls;
        let now = Instant::now();
        if let Some(attempt) = &bp.settings.wifi_card_attempt
            && (!steam_launcher || hide_host || ctrl.unavailable || !ctrl.wifi_scan_device_ready
                || attempt.retired(scope, ctrl.wifi_scan_epoch, ctrl.wifi_receipt_epoch,
                    ctrl.wifi_busy, ctrl.wifi_scanning(),
                    ctrl.wifi_join_result(attempt.ticket, now).is_some(),
                    ctx.cumulative_frame_nr(), now))
        {
            bp.settings.wifi_card_attempt = None;
        }
        let (projection, readback) = project_internet_root_wifi(&bp.sys_status, hide_host);
        let wifi_proxy_mode = projection.scoped_wifi_proxy_mode();
        let reachability = projection.reachability;
        if steam_launcher {
            use crate::bigpicture::system::{RadioError, RadioState};
            // Use confirmed radio state, not an SSID or optimistic write.
            match ctrl.radios.wifi {
                RadioState::On | RadioState::Off => {
                    let on = ctrl.radios.wifi == RadioState::On;
                    let target = ctrl.wifi_toggle_target();
                    let note = if on && ctrl.radios.ssh_active {
                        t!("Wi-Fi changes blocked while SSH is active")
                    } else if ctrl.pending_radio || ctrl.wifi_busy || ctrl.loading {
                        t!("Wi-Fi operation pending")
                    } else if f.app.demo || ctrl.unavailable || ctrl.radio_error == RadioError::Unavailable {
                        t!("Unavailable")
                    } else if ctrl.radio_error == RadioError::Unconfirmed {
                        t!("Wireless change not confirmed.")
                    } else { "" };
                    out.push(toggle_enabled("net-wifi-enable", t!("Enable Wi-Fi"), note, on,
                        target.is_some() && !f.app.demo,
                        act(move |bp, f, ctx| {
                            // Reject a stale rendered row. The monitor independently
                            // rechecks pending/SSH and observes actual readback.
                            if radio_settings_action(bp, f, ctx, INTERNET, scope)
                                && bp.sys_status.controls.wifi_toggle_target() == Some(!on)
                            {
                                bp.settings.wifi_card_attempt = None;
                                bp.system.set_wifi(!on, ctx);
                                ctx.request_repaint();
                            }
                        }),
                    ));
                }
                RadioState::Unknown | RadioState::Unavailable => {
                    let reason = if ctrl.pending_radio || ctrl.wifi_busy || ctrl.loading {
                        t!("Wi-Fi operation pending")
                    } else if ctrl.radios.wifi == RadioState::Unknown {
                        t!("Unknown")
                    } else {
                        t!("Unavailable")
                    };
                    out.push(toggle_enabled("net-wifi-enable", t!("Enable Wi-Fi"), reason, false, false,
                        act(|_, _, _| {})));
                }
            }
            out.push(Row::Info { label: t!("Connection").into(), value: bp.sys_status.wifi_detail().into() });
        } else if bp.is_steam_skin() {
            out.push(Row::Info { label: t!("Wi-Fi").into(), value: bp.sys_status.wifi_detail().into() });
        } else {
            let signal = readback.and_then(|group| group.ap.as_ref()).and_then(|ap| ap.signal);
            out.extend(default_network_readout_rows(projection, signal));
        }
        // Distinct from the AP connection row and the Steam-account Internet
        // row: this is the currently admitted Wi-Fi interface's own result.
        out.push(wifi_reachability_row(reachability));
        if let Some(notice) = internet_wifi_notice(
            ctrl.radio_error == crate::bigpicture::system::RadioError::SshSessionActive,
            if ctrl.wifi_hidden_join_pending() { Some(t!("Connecting…")) }
            else { ctrl.wifi_status.as_deref() },
        ) {
            out.push(notice);
        }
        out.push(Row::Button {
            key: "net-wifi-scan".into(),
            icon: icons::SEARCH,
            label: if ctrl.wifi_scanning() {
                t!("Scanning Wi-Fi…").into()
            } else {
                t!("Scan Wi-Fi").into()
            },
            danger: false,
            checked: ctrl.wifi_scanning(),
            act: act(move |bp, f, ctx| {
                if radio_settings_action(bp, f, ctx, INTERNET, scope) && !bp.sys_status.controls.wifi_busy {
                    bp.settings.wifi_card_attempt = None;
                    bp.system.scan_wifi(ctx);
                }
            }),
        });
        out.push(Row::Button {
            key: "net-wifi-hidden".into(),
            icon: icons::LINK,
            label: t!("Connect to hidden network").into(),
            danger: false,
            checked: false,
            act: act(move |bp, f, ctx| {
                if !radio_settings_action(bp, f, ctx, INTERNET, scope) {
                    return;
                }
                bp.settings.wifi_card_attempt = None;
                bp.settings.wifi_modal = Some(WifiModalState::Connect {
                    ssid: String::new(),
                    security: net_diag::WifiSecurity::Wpa2,
                    hidden: true,
                    psk: String::new(),
                    scope,
                    active_field: 0,
                    osk_open: true,
                    open_network: false,
                    manual_retry: None,
                    submitted_at: None,
                    origin: WifiOrigin::Hidden,
                    scan_epoch: None,
                    show_psk: false,
                    error: None,
                });
            }),
        });
        if ctrl.wifi_detail.is_some() {
            if let Some(ticket) = ctrl.wifi_disconnect_ticket() {
                out.push(Row::Button {
                    key: "net-wifi-disconnect".into(),
                    icon: icons::SIGN_OUT,
                    label: t!("Disconnect Wi-Fi").into(),
                    danger: true,
                    checked: false,
                    act: act(move |bp, f, ctx| {
                        if !radio_settings_action(bp, f, ctx, INTERNET, scope) { return; }
                        if wifi_current_gesture(ctx, scope, |a| a.disconnect) != Some(ticket)
                            || bp.sys_status.controls.wifi_disconnect_ticket() != Some(ticket)
                            || !bp.system.disconnect_wifi(ticket, ctx)
                        {
                            restore_wifi_origin(bp, &WifiOrigin::Scan);
                            f.actions.push(Action::Toast(t!("Wireless change not confirmed.").into()));
                            return;
                        }
                        bp.settings.wifi_card_attempt = None;
                    }),
                });
            } else {
                out.push(Row::Info {
                    label: t!("Disconnect Wi-Fi").into(),
                    value: if ctrl.radios.ssh_active { t!("Wi-Fi changes blocked while SSH is active") }
                        else { t!("Unavailable") }.into(),
                });
            }
        }
        let retry_key = wifi_retry_visit_key(ctx);
        let retry_ticket = ctx.data(|d| d.get_temp::<(RadioSettingsVisit, u64)>(retry_key))
            .filter(|(visit, _)| *visit == scope).map(|(_, ticket)| ticket);
        let inventory_start = out.len();
        for (idx, net) in wifi_ap_rows(&ctrl.wifi_networks, steam_launcher) {
            let ssid = net.ssid.clone();
            let sec = net.security;
            let in_use = net.in_use;
            let origin = WifiOrigin::ap(net, &ctrl.wifi_networks);
            let key = wifi_ap_key(idx, &net.bssid);
            let row_id = wifi_row(&key);
            let scan_epoch = ctrl.wifi_scan_epoch;
            let manual_retry = retry_ticket.filter(|ticket| steam_launcher
                && ctrl.wifi_saved_retry_available(*ticket, &net.bssid, now));
            let phase = if steam_launcher {
                bp.settings.wifi_card_attempt.as_ref().and_then(|attempt| {
                    attempt.phase(net, &ctrl.wifi_networks, scan_epoch, ctrl.wifi_receipt_epoch,
                        ctrl.wifi_busy, ctrl.wifi_join_result(attempt.ticket, now).is_some(), now)
                })
            } else {
                None
            };
            let failure = phase.and_then(WifiCardPhase::failure_label)
                .map(|label| radio_failure_row(&key, label));
            let label = if manual_retry.is_some() {
                format!("{} · {}", steam_wifi_card_title(&ssid, None), t!("Re-enter password"))
            } else if steam_launcher {
                steam_wifi_card_title(&ssid, phase)
            } else {
                // Legacy surfaces retain their existing detailed text layout.
                let band = net.band.label();
                let band_part = if band.is_empty() { String::new() } else { format!(" · {band}") };
                let state_badge = if in_use {
                    format!(" · {}", t!("Connected"))
                } else if net.saved {
                    format!(" · {}", t!("Saved"))
                } else {
                    String::new()
                };
                let signal_text = net.signal.map_or_else(|| t!("Unknown").to_owned(), |n| format!("{n}%"));
                format!("{ssid} ({signal_text}{band_part} · {}{state_badge})", sec.label())
            };
            out.push(Row::Button {
                key,
                icon: icons::LINK,
                label,
                danger: false,
                checked: if steam_launcher {
                    ctrl.wifi_scan_device_ready
                        && ctrl.radios.wifi == crate::bigpicture::system::RadioState::On
                        && origin.confirmed_active(&ctrl.wifi_networks)
                } else { in_use },
                act: act(move |bp, f, ctx| {
                    if !radio_settings_action(bp, f, ctx, INTERNET, scope) { return; }
                    if steam_launcher && activate_connected_wifi_card(bp, ctx, scope, row_id, &origin, in_use) {
                        return;
                    }
                    if !wifi_pointer_target(ctx, row_id, &origin) {
                        restore_wifi_origin(bp, &WifiOrigin::Scan); return;
                    }
                    let live = &bp.sys_status.controls;
                    let Some(index) = origin.ap_index(&live.wifi_networks) else {
                        restore_wifi_origin(bp, &WifiOrigin::Scan);
                        f.actions.push(Action::Toast(t!("Wi-Fi connection not confirmed.").into()));
                        return;
                    };
                    if live.wifi_busy || live.unavailable || live.pending_radio || !live.wifi_scan_device_ready {
                        f.actions.push(Action::Toast(t!("Wi-Fi connection not confirmed.").into()));
                        return;
                    }
                    let net = &live.wifi_networks[index];
                    if in_use || net.in_use { return; }
                    // A refreshed/reordered snapshot can still contain the
                    // unique same AP. Use its live epoch and profile binding.
                    let (bssid, ssid, sec) = (net.bssid.clone(), net.ssid.clone(), net.security);
                    let saved = net.saved_uuid.is_some();
                    let scan_epoch = live.wifi_scan_epoch;
                    if let Some(ticket) = manual_retry {
                        if wifi_current_gesture(ctx, scope, |a| a.retry) != Some(ticket)
                            || !live.wifi_saved_retry_available(ticket, &bssid, Instant::now())
                        {
                            return;
                        }
                    }
                    if manual_retry.is_none() && (saved || !sec.requires_password()) {
                        let before_receipt = live.wifi_receipt_epoch;
                        match bp.system.connect_wifi_ap(scan_epoch, &bssid, &ssid, sec, None, None, ctx) {
                            Ok(ticket) => {
                                remember_wifi_card(bp, &origin, scope, ticket, scan_epoch, before_receipt, ctx);
                                if steam_launcher && saved && sec.requires_password() {
                                    ctx.data_mut(|d| d.insert_temp(retry_key, (scope, ticket)));
                                }
                            }
                            Err(reason) => f.actions.push(Action::Toast(wifi_admission_feedback(reason))),
                        }
                    } else {
                        bp.settings.wifi_card_attempt = None;
                        bp.settings.wifi_modal = Some(WifiModalState::Connect {
                            ssid: ssid.clone(),
                            security: sec,
                            hidden: false,
                            psk: String::new(),
                            scope,
                            active_field: 1,
                            osk_open: true,
                            open_network: false,
                            origin: origin.clone(),
                            scan_epoch: Some(scan_epoch),
                            manual_retry,
                            submitted_at: None,
                            show_psk: false,
                            error: None,
                        });
                    }
                }),
            });
            out.extend(failure);
        }
        if steam_launcher && let Some(actions) = out[..inventory_start].iter().position(|r| {
            matches!(r, Row::Button { key, .. } if key == "net-wifi-scan")
        }) {
            let inventory_count = out.len() - inventory_start;
            out[actions..].rotate_right(inventory_count);
        }
        for (idx, saved) in wifi_saved_rows(&ctrl.saved_wifi) {
            if !saved.active {
                let origin = WifiOrigin::reconnect(&saved.uuid, &ctrl.saved_wifi);
                let row_id = wifi_row(&wifi_saved_connect_key(idx, &saved.uuid));
                out.push(Row::Button {
                    key: wifi_saved_connect_key(idx, &saved.uuid),
                    icon: icons::LINK,
                    label: format!("{} · {}", t!("Connect"), saved.name),
                    danger: false,
                    checked: false,
                    act: act(move |bp, f, ctx| {
                        if f.app.demo || f.app.exiting { return; }
                        let live = &bp.sys_status.controls;
                        let Some(index) = origin.profile_index(&live.saved_wifi)
                            .filter(|_| wifi_pointer_target(ctx, row_id, &origin)) else {
                            restore_wifi_origin(bp, &WifiOrigin::Scan); return;
                        };
                        if live.wifi_busy || live.unavailable || live.loading || live.pending_radio { return; }
                        let uuid = live.saved_wifi[index].uuid.clone();
                        bp.settings.wifi_card_attempt = None;
                        bp.system.reconnect_saved_wifi(uuid, ctx);
                    }),
                });
            }
            let origin = WifiOrigin::forget(&saved.uuid, &ctrl.saved_wifi);
            let row_id = wifi_row(&wifi_saved_forget_key(idx, &saved.uuid));
            let label = format!("{} · {}", t!("Forget"), saved.name);
            let Some(evidence) = observed_wifi_forget(&origin, ctrl, bp.sys_status.visible_wifi_link()) else {
                // No destructive target when the saved identity or current
                // activity/association is ambiguous or temporarily unavailable.
                out.push(Row::Info { label, value: if saved.active && ctrl.radios.ssh_active {
                    t!("Wi-Fi changes blocked while SSH is active")
                } else if ctrl.wifi_busy || ctrl.pending_radio {
                    t!("Another Wi-Fi change is pending.")
                } else { t!("Unavailable") }.into() });
                continue;
            };
            out.push(Row::Button {
                key: wifi_saved_forget_key(idx, &saved.uuid),
                icon: icons::TRASH,
                label,
                danger: true,
                checked: false,
                act: act(move |bp, f, ctx| {
                    if !radio_settings_action(bp, f, ctx, INTERNET, scope)
                        || ctx.will_discard() || bp.settings.wifi_modal.is_some() { return; }
                    let live = &bp.sys_status.controls;
                    if observed_wifi_forget(&origin, live, bp.sys_status.visible_wifi_link()) != Some(evidence)
                        || !current_wifi_forget_presented(ctx, scope, row_id, &origin, evidence)
                    {
                        bp.focus.take_press();
                        restore_wifi_origin(bp, &WifiOrigin::Scan);
                        f.actions.push(Action::Toast(t!("Wireless change not confirmed.").into()));
                        return;
                    }
                    bp.settings.wifi_card_attempt = None;
                    bp.settings.wifi_modal = Some(WifiModalState::ForgetConfirm {
                        origin: origin.clone(), scope, evidence, input: WifiForgetInput::default(),
                        focus_confirm: false,
                    });
                    bp.focus.take_press();
                    ctx.request_repaint();
                }),
            });
        }
        wifi_proxy_mode
    };
    // Keep the existing review and action rows in their original position.
    // Their established reducer settles any current reply before the status read.
    let offline_rows = if f.app.demo {
        Vec::new()
    } else {
        super::account::session_offline_rows(bp, f, true)
    };
    out.push(internet_account_row(super::super::steam_ui::chrome::steam_connection_status(f)));
    if !steam_launcher {
        poll_clock_diag(bp, f, ctx);
        out.extend([
        Row::Info {
            label: t!("Cold-Boot Clock Sync").into(),
            value: format_clock_diag_status(bp),
        },
        Row::Button {
            key: "net-clock-diag".into(),
            icon: icons::REFRESH,
            label: t!("Run Clock Sync Diagnostics").into(),
            danger: false,
            checked: false,
            act: act(move |bp, f, ctx| {
                schedule_clock_diag(bp, f, ctx, true);
            }),
        },
        Row::Button {
            key: "net-clock-sync-now".into(),
            icon: icons::CLOCK,
            label: t!("Sync System Clock Now").into(),
            danger: false,
            checked: false,
            act: act(|bp, _, ctx| {
                if !matches!(bp.clock_recovery_status, clock_recovery::ClockRecoveryStatus::SyncInProgress) {
                    prepare_clock_sync(bp, current_wake_epoch(), Instant::now(), net_diag::current_unix_secs());
                }
                bp.trigger_clock_sync(ctx);
            }),
        },
        ]);
    }
    out.extend(offline_rows);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if steam_launcher {
        // Independent read-only proxy mode for the currently scoped Wi-Fi
        // association only; distinct from inherited environment proxy hints,
        // never borrows disconnected Wi-Fi or Ethernet state, and exposes no
        // write action.
        out.push(internet_advanced_proxy_row(wifi_proxy_mode));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if steam_launcher && !f.app.demo && !f.app.exiting
        && let Some(ethernet) = bp.sys_status.controls.ethernet_readback()
    {
        // Independent read-only section, never a checked Wi-Fi/action row.
        out.extend(ethernet_root_rows(ethernet));
    }
    out
}

const RECORDING_MODES: [recording::RecordingMode; 3] = [
    recording::RecordingMode::Off,
    recording::RecordingMode::Manual,
    recording::RecordingMode::Background,
];
const RECORDING_QUALITIES: [recording::RecordingQuality; 3] = [
    recording::RecordingQuality::Low,
    recording::RecordingQuality::Medium,
    recording::RecordingQuality::High,
];
const RECORDING_BUFFER_STEPS_MIN: [u16; 7] = [5, 15, 30, 45, 60, 90, 120];
const RECORDING_STORAGE_STEPS_GB: [u16; 7] = [1, 4, 8, 16, 32, 48, 64];

pub(crate) fn step_recording_mode(
    current: recording::RecordingMode,
    delta: i32,
) -> recording::RecordingMode {
    step_in(&RECORDING_MODES, current, delta)
}

pub(crate) fn step_recording_quality(
    current: recording::RecordingQuality,
    delta: i32,
) -> recording::RecordingQuality {
    step_in(&RECORDING_QUALITIES, current, delta)
}

// Config accepts every integer within the range. Rounding to the nearest
// preset before stepping skips a valid neighbour (29 minutes -> 45).
fn recording_slider_step(steps: &[u16], current: u16, delta: i32) -> u16 {
    let (Some(&min), Some(&max)) = (steps.first(), steps.last()) else {
        return current;
    };
    let current = current.clamp(min, max);
    if delta == 0 {
        return current;
    }
    match steps.binary_search(&current) {
        Ok(_) => step_nearest_u16(steps, current, delta),
        Err(upper) if delta < 0 => steps[upper - 1],
        Err(upper) => steps[upper],
    }
}

pub(crate) fn step_recording_buffer_minutes(current: u16, delta: i32) -> u16 {
    recording_slider_step(&RECORDING_BUFFER_STEPS_MIN, current, delta)
}

pub(crate) fn step_recording_storage_gb(current: u16, delta: i32) -> u16 {
    recording_slider_step(&RECORDING_STORAGE_STEPS_GB, current, delta)
}

fn recording_mode_feedback(
    result: Result<recording::RecordingConfigCommit, recording::RecordingConfigUpdateError>,
    display_status: impl FnOnce() -> String,
) -> Option<String> {
    use recording::{
        RecordingConfigCommit, RecordingConfigUpdateError as UpdateErr,
        RecordingMode, RecordingTeardownOutcome as Teardown,
    };
    match result {
        Err(UpdateErr::Preflight { reason, .. }) => Some(i18n::tr(reason).to_owned()),
        Err(UpdateErr::Persist(e)) => {
            // The error kind is diagnostic; never put arbitrary IO/path
            // text in a user-facing translated configuration notice.
            tracing::warn!(kind = ?e.kind(), "Recording preference write failed");
            Some(match e.kind() {
                std::io::ErrorKind::StorageFull => t!("Recording destination volume is full"),
                std::io::ErrorKind::QuotaExceeded => t!("Recording destination filesystem quota exceeded"),
                _ => t!("Could not save settings."),
            }.to_owned())
        }
        Ok(RecordingConfigCommit { mode, teardown: Teardown::Clean }) => {
            if mode == RecordingMode::Off { None } else { Some(display_status()) }
        }
        Ok(RecordingConfigCommit { mode: RecordingMode::Off, teardown: Teardown::Stopping { .. } }) => {
            // Preference committed as Off while the close/stop worker is still
            // running; report truthfully without blaming settings persistence
            // or claiming early worker exit.
            Some(format!("{} · {}", t!("Recording off"), t!("Stopping…")))
        }
        Ok(RecordingConfigCommit { mode: RecordingMode::Off, teardown: Teardown::Failed { reason, .. } }) => {
            // Preference committed as Off and authorization was revoked;
            // report only the privacy-safe teardown category, never raw paths
            // or a false settings-save error.
            Some(format!(
                "{} · {}",
                t!("Recording off"),
                recording::capture_save_failure_label(reason),
            ))
        }
        Ok(RecordingConfigCommit { teardown: Teardown::Stopping { .. }, .. }) => {
            Some(display_status())
        }
        Ok(RecordingConfigCommit { teardown: Teardown::Failed { reason, .. }, .. }) => {
            Some(format!(
                "{} · {}",
                display_status(),
                recording::capture_save_failure_label(reason),
            ))
        }
    }
}

fn change_recording_storage_limit(
    saved: &recording::RecordingConfig,
    delta: i32,
    write: impl FnOnce(recording::RecordingConfig) -> std::io::Result<()>,
    emit: impl FnOnce(Action),
) {
    let mut next = saved.clone();
    next.max_storage_gb = step_recording_storage_gb(saved.max_storage_gb, delta);
    if next.max_storage_gb != saved.max_storage_gb
        && let Err(error) = write(next)
    {
        emit(Action::Toast(error.to_string()));
    }
}

fn recording_storage_row(saved: &recording::RecordingConfig) -> Row {
    // A saved quota is not a report of active capture or ring-buffer duration.
    let storage_gb = saved.max_storage_gb.clamp(1, 64);
    let shown_mode = saved.mode;
    slider_choice(
        "rec-max-storage",
        &t!("Max local recording storage ({gb} GB)", gb = storage_gb),
        t!("1–64 GB. Saved clips are kept. Recording stops if space runs out."),
        format!("{storage_gb} {}", t!("GB")),
        storage_gb == 1,
        storage_gb == 64,
        f32::from(storage_gb - 1) / 63.0,
        step_act(move |_, f, _, delta| {
            let mut mgr = recording::RecordingManager::global()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let saved = mgr.config().clone();
            if saved.mode != shown_mode || saved.max_storage_gb != storage_gb {
                f.actions.push(Action::Toast(t!("Recording state changed").into()));
                return;
            }
            change_recording_storage_limit(
                &saved,
                delta,
                |next| mgr.update_config(next),
                |action| f.actions.push(action),
            );
        }),
    )
}

/// Read only the closed live replay window for the current scope. The saved
/// minute setting, wall time and earlier tickets are not retention witnesses.
pub(super) fn recording_retained_replay_row(
    target: Option<&recording::RecordingScope>,
    readback: impl FnOnce(&recording::RecordingScope) -> Option<recording::RecordingCapabilityReadback>,
) -> Row {
    use recording::{RecordingCapabilityReadback, RecordingReadbackPhase};

    let value = match target.map(readback) {
        None => t!("No authorized game recording session").into(),
        Some(None) => t!("Unknown").into(),
        Some(Some(RecordingCapabilityReadback {
            phase: RecordingReadbackPhase::Healthy { .. },
            sealed_replay_ms: Some(ms),
        })) => {
            if let Ok(seconds) = u32::try_from(ms / 1000) {
                let time = recording::format_duration_secs(seconds);
                if ms % 1000 == 0 { time } else { format!("{time}.{:03}", ms % 1000) }
            } else {
                t!("Unknown").into()
            }
        }
        Some(Some(RecordingCapabilityReadback {
            phase: RecordingReadbackPhase::RebuildingGameAudio,
            ..
        })) => t!("Rebuilding game audio. Saving needs a new complete 30-second window.").into(),
        Some(Some(RecordingCapabilityReadback {
            phase: RecordingReadbackPhase::Failed { reason },
            ..
        })) => recording::capture_unavailable_label(reason).into(),
        Some(Some(_)) => t!("Unavailable").into(),
    };
    Row::Info { label: t!("Current retained replay").into(), value }
}

fn change_recording_buffer_preference(
    saved: &recording::RecordingConfig,
    delta: i32,
    write: impl FnOnce(recording::RecordingConfig) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut next = saved.clone();
    next.buffer_minutes = step_recording_buffer_minutes(saved.buffer_minutes, delta);
    if next.buffer_minutes == saved.buffer_minutes {
        return Ok(());
    }
    write(next)
}

fn recording_height_label(height: u16) -> String {
    if height == 0 { t!("Automatic").to_owned() } else { format!("{height}p") }
}

fn change_recording_height(
    shown: (recording::RecordingMode, u16), saved: &recording::RecordingConfig,
    change: ChoiceChange,
    write: impl FnOnce(recording::RecordingConfig) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let heights = &recording::RECORDING_MAX_HEIGHTS;
    if (saved.mode, saved.max_height) != shown {
        return Err(std::io::Error::other(t!("Recording state changed")));
    }
    let Some(index) = heights.iter().position(|&v| v == shown.1) else {
        return Err(std::io::Error::other(t!("Recording state changed")));
    };
    let next = heights[change.index(heights.len(), index)];
    if next == shown.1 { return Ok(()); }
    write(recording::RecordingConfig { max_height: next, ..saved.clone() })
}

fn recording_height_row(cfg: &recording::RecordingConfig) -> Row {
    let shown = (cfg.mode, cfg.max_height);
    let heights = recording::RECORDING_MAX_HEIGHTS;
    let selected = heights.iter().position(|&v| v == shown.1);
    choice(
        "rec-max-height", t!("Maximum recording resolution"),
        t!("Limits video height starting with the next recording. Smaller sources are not enlarged."),
        recording_height_label(shown.1), selected == Some(0), selected == Some(heights.len() - 1),
        keyed_menu_step(heights.map(|v| (format!("rec-height-{v}"), recording_height_label(v))),
            selected, move |_, f, _, change| {
                let mut mgr = recording::RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
                let saved = mgr.config().clone();
                if let Err(error) = change_recording_height(shown, &saved, change, |next| mgr.update_config(next)) {
                    f.actions.push(Action::Toast(error.to_string()));
                }
            }),
    )
}

fn change_recording_hardware(
    shown: bool, saved: bool, available: Option<bool>,
    write: impl FnOnce(bool) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if available != Some(true) || shown != saved {
        return Err(std::io::Error::other(t!("Recording state changed")));
    }
    write(!saved)
}

fn recording_hardware_row(
    shown: bool, available: Option<bool>, running: Option<recording::RecordingEncoderReadback>,
) -> Row {
    let mut note = match available {
        None => t!("Checking hardware encoding support").to_owned(),
        Some(false) => t!("Hardware encoding is unavailable on this device").to_owned(),
        Some(true) => t!("Applies to the next authorized recording. Uses software when hardware cannot be verified.").to_owned(),
    };
    if let Some(running) = running {
        note.push_str(" ");
        note.push_str(match running {
            recording::RecordingEncoderReadback::Hardware => t!("Current recording: hardware encoder."),
            recording::RecordingEncoderReadback::Software => t!("Current recording: software encoder."),
        });
    }
    toggle_enabled(
        "rec-hardware-encoding", t!("Use hardware encoding"), &note, shown,
        available == Some(true),
        act(move |_, f, _| {
            let Ok(mut mgr) = recording::RecordingManager::global().try_lock() else {
                f.actions.push(Action::Toast(t!("Recording is busy").into()));
                return;
            };
            let saved = mgr.config().allow_hardware_encoding;
            let fresh = mgr.hardware_encoding_available();
            if let Err(error) = change_recording_hardware(shown, saved, fresh, |next| mgr.update_hardware_encoding(next)) {
                f.actions.push(Action::Toast(error.to_string()));
            }
        }),
    )
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecordingRecoveryScope {
    account: u64,
    login: u64,
    launch_epoch: u64,
    page_epoch: u64,
    viewport: egui::ViewportId,
}

#[cfg(any(target_os = "linux", test))]
impl RecordingRecoveryScope {
    fn continues(self, presented: Option<Self>, now: u64, previous: u64) -> bool {
        self.account != 0 && self.login != 0 && self.launch_epoch != 0
            && presented == Some(self) && now.checked_sub(previous).is_some_and(|gap| gap <= 1)
    }
}

fn recording_settings_viewer(bp: &BigPicture, f: &Frame) -> Option<u64> {
    if bp.is_lock_screen_active() || bp.pin_modal_open() || bp.activate_product.is_open() {
        return None;
    }
    crate::bigpicture::signed_recording_owner(f.app)
}

#[cfg(target_os = "linux")]
fn recording_recovery_scope_for_app(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context)
    -> Option<RecordingRecoveryScope>
{
    if !bp.active || bp.deck_preview || bp.page() != Page::Settings || !bp.settings.is_section(super::GAME_RECORDING)
        || bp.is_lock_screen_active() || bp.pin_modal_open() || bp.activate_product.is_open()
        || bp.cloud_conflict.is_open() || bp.launch_dialog || bp.osk_open()
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.guide_chord_sheet
        || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some() || bp.shortcut_picker.is_some()
        || super::settings_dropdown_visible(bp) || app.recording_private_surface()
        || !ctx.input(|i|i.raw.focused && i.viewport().minimized != Some(true))
    { return None; }
    let account = crate::bigpicture::signed_recording_owner(app)?;
    let login = app.qam_identity_epochs().0;
    (login != 0).then_some(RecordingRecoveryScope { account, login,
        launch_epoch: app.state.launch_epoch, page_epoch: bp.page_focus_epoch, viewport: ctx.viewport_id() })
}

#[cfg(target_os = "linux")]
fn recording_recovery_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<RecordingRecoveryScope> {
    recording_recovery_scope_for_app(bp,f.app,ctx)
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct RecordingRecoveryVisit {
    scope: RecordingRecoveryScope,
    lease: u64,
    last_frame: u64,
    last_pass: u64,
    pending: Option<(Instant, std::sync::Arc<std::sync::atomic::AtomicBool>, recording::RecordingRecoveryRead)>,
}

#[cfg(target_os = "linux")]
pub(in crate::bigpicture) fn cancel_recording_recovery_view(ctx: &egui::Context) {
    use std::sync::atomic::Ordering;
    let id=egui::Id::new(("settings-recording-cold-recovery",ctx.viewport_id()));
    if let Some(visit)=ctx.data(|d|d.get_temp::<RecordingRecoveryVisit>(id)) {
        if let Some((_,running,_))=visit.pending { running.store(false,Ordering::Release); }
        ctx.data_mut(|d|d.remove::<RecordingRecoveryVisit>(id));
    }
}

#[cfg(target_os = "linux")]
pub(in crate::bigpicture) fn retire_unpresented_recording_recovery(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context) {
    use std::sync::atomic::Ordering;
    let id = egui::Id::new(("settings-recording-cold-recovery", ctx.viewport_id()));
    if let Some(visit) = ctx.data(|d| d.get_temp::<RecordingRecoveryVisit>(id))
        && (recording_recovery_scope_for_app(bp,app,ctx)!=Some(visit.scope)
            || visit.last_frame!=ctx.cumulative_frame_nr()
            || visit.last_pass!=ctx.cumulative_pass_nr() || ctx.will_discard())
    {
        if let Some((_,running,_)) = visit.pending { running.store(false, Ordering::Release); }
        ctx.data_mut(|d| d.remove::<RecordingRecoveryVisit>(id));
    }
}

#[cfg(target_os = "linux")]
fn recording_recovery_status(data: recording::RecordingRecoveryPreview) -> String {
    let mut parts=Vec::new();
    if data.review!=0 { parts.push(t!("{count} interrupted recording(s) need verification",count=data.review).to_owned()); }
    if data.unavailable!=0 { parts.push(t!("{count} interrupted recording(s) cannot be verified",count=data.unavailable).to_owned()); }
    if data.incomplete { parts.push(t!("Recording recovery check is incomplete").to_owned()); }
    if parts.is_empty() { parts.push(t!("No verified interrupted recording was found").to_owned()); }
    parts.join(" · ")
}

#[cfg(target_os = "linux")]
fn recording_recovery_rows(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Vec<Row> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    const DISPLAY_TTL: Duration = Duration::from_secs(30);
    static LEASE: AtomicU64 = AtomicU64::new(1);
    let id = egui::Id::new(("settings-recording-cold-recovery", ctx.viewport_id()));
    let frame = ctx.cumulative_frame_nr();
    let current = recording_recovery_scope(bp, f, ctx);
    let previous = ctx.data(|d| d.get_temp::<RecordingRecoveryVisit>(id));
    let mut retained = previous.and_then(|visit| {
        if visit.scope.continues(current, frame, visit.last_frame) { Some(visit) }
        else {
            if let Some((_, running, _)) = visit.pending { running.store(false, Ordering::Release); }
            None
        }
    });
    let Some(scope) = current else {
        ctx.data_mut(|d| d.remove::<RecordingRecoveryVisit>(id));
        return Vec::new();
    };
    let mut visit = retained.take().unwrap_or_else(|| RecordingRecoveryVisit {
        scope, lease: LEASE.fetch_add(1, Ordering::Relaxed), last_frame: frame,
        last_pass: ctx.cumulative_pass_nr(), pending: None,
    });
    visit.last_frame = frame;
    visit.last_pass = ctx.cumulative_pass_nr();
    if visit.pending.as_ref().is_some_and(|(started, running, read)| started.elapsed() >= DISPLAY_TTL
        && !(running.load(Ordering::Acquire) && read.progress.try_lock().ok().is_some_and(|value|
            value.as_ref().is_some_and(|result|result.as_ref().is_ok_and(|p|p.incomplete)))))
    {
        if let Some((_, running, _)) = visit.pending.take() { running.store(false, Ordering::Release); }
    }
    let current_root=recording::RecordingManager::try_global().and_then(|m|m.try_lock().ok())
        .map(|m|m.recordings_dir_path());
    let retired=visit.pending.as_ref().is_some_and(|(_,_,read)|
        current_root.as_ref().is_some_and(|path|!read.root_matches(path.as_deref())) || !read.refresh_visit());
    if retired {
        if let Some((_,running,_))=visit.pending.take(){running.store(false,Ordering::Release);}
    }
    let lease = visit.lease;
    let mut status = retired.then(||t!("Unable to check interrupted recordings").to_owned());
    let mut review_details = Vec::new();
    let mut checking = false;
    if let Some((started, running, read)) = &visit.pending {
        let ready = read.progress.try_lock().ok().and_then(|output| {
            output.as_ref().map(|outcome| outcome.as_ref().ok().copied())
        });
        let ready = if running.load(Ordering::Acquire) { ready } else { Some(None) };
        match ready {
            Some(Some(data)) => {
                if data.review != 0 {
                    for detail in data.details.iter().flatten() {
                        let length = format!("{:.1}", detail.duration_ms as f64 / 1000.0);
                        let mib = format!("{:.1}", detail.bytes as f64 / (1024.0 * 1024.0));
                        review_details.push(Row::Info {
                            label: t!("Interrupted recording · verification required").into(),
                            value: t!("{length} s · {size} MiB", length = length, size = mib).into(),
                        });
                    }
                }
                // Keep the actual visible visit alive. The worker only
                // rechecks directory identity until the next explicit Check.
                ctx.request_repaint_after(Duration::from_millis(500));
                status = Some(recording_recovery_status(data));
            }
            Some(None) => status = Some(t!("Unable to check interrupted recordings").into()),
            // Worker has a two-second per-step budget. Leave a small
            // delivery margin for its final incomplete cursor receipt.
            None if started.elapsed() < Duration::from_secs(3) => {
                checking = true;
                ctx.request_repaint_after(Duration::from_millis(120));
                status = Some(t!("Checking interrupted recordings…").into());
            }
            None => {
                running.store(false, Ordering::Release);
                status = Some(t!("Recording recovery check timed out").into());
            }
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, visit));
    let mut rows = Vec::new();
    // Keep the row ID and focus while the one read-only request is running.
    rows.push(action_row(&format!("rec-cold-preview-{lease}"), icons::REFRESH,
        t!("Check interrupted recordings"), act(move |bp, f, ctx| {
                let fresh = recording_recovery_scope(bp, f, ctx);
                let Some(mut visit) = ctx.data(|d| d.get_temp::<RecordingRecoveryVisit>(id)) else { return; };
                if checking || fresh != Some(scope) || visit.scope != scope || visit.lease != lease
                    || visit.last_frame != frame || ctx.cumulative_frame_nr() != frame
                    || visit.last_pass != ctx.cumulative_pass_nr() || ctx.will_discard() { return; }
                let previous = visit.pending.take();
                // Pass only the live incomplete cursor belonging to this
                // exact visit. A repeated invocation must not restart at zero.
                let continuation = previous.as_ref().filter(|(_, running, read)| running.load(Ordering::Acquire)
                    && read.progress.try_lock().ok().is_some_and(|value|
                        value.as_ref().is_some_and(|result|result.as_ref().is_ok_and(|p|p.incomplete))));
                let running = continuation.map(|(_, running, _)|running.clone())
                    .unwrap_or_else(||Arc::new(AtomicBool::new(true)));
                let result = recording::RecordingManager::global().try_lock()
                    .map_err(|_|std::io::Error::from(std::io::ErrorKind::WouldBlock))
                    .and_then(|manager| manager.begin_cold_recovery_preview(scope.account, running.clone(),
                        continuation.map(|(_,_,read)|read)));
                match result {
                    Ok(read) => {
                        if continuation.is_none() && let Some((_,old,_))=previous { old.store(false,Ordering::Release); }
                        visit.pending = Some((Instant::now(),running,read));
                        ctx.data_mut(|d|d.insert_temp(id,visit));
                        ctx.request_repaint_after(Duration::from_millis(120));
                    }
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock => {
                        // A transient worker contention must not discard
                        // a usable continuation or silently restart.
                        visit.pending = previous;
                        ctx.data_mut(|d|d.insert_temp(id,visit));
                        f.actions.push(Action::Toast(t!("Recording is busy").into()));
                    }
                    Err(_) => {
                        running.store(false,Ordering::Release);
                        if let Some((_,old,_))=previous { old.store(false,Ordering::Release); }
                        ctx.data_mut(|d|d.insert_temp(id,visit));
                        f.actions.push(Action::Toast(t!("Unable to check interrupted recordings").into()));
                    }
                }
        })));
    if let Some(value) = status {
        rows.push(Row::Info { label: t!("Recording recovery preview · read only").into(), value });
    }
    rows.extend(review_details);
    rows
}

pub(super) fn game_recording_rows(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Vec<Row> {
    let viewer = recording_settings_viewer(bp, f);
    let target = crate::bigpicture::recording_identity(f.app)
        .filter(|launch| Some(launch.0) == viewer && !f.app.recording_private_surface()
            && f.app.recording_ui.matches_session(launch.0, f.app.state.launch_epoch, Some(*launch)))
        .and_then(|launch| f.app.recording_ui.target(Some(launch)));
    #[cfg(not(target_os = "linux"))]
    let _ = ctx;
    let (cfg, recording_status, hardware_available, encoder_readback) = {
        let mgr = recording::RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
        (mgr.config().clone(), mgr.scoped_settings_status(target).to_owned(), mgr.hardware_encoding_available(),
            viewer.and_then(|owner| mgr.recording_encoder_readback(owner)))
    };
    let mode_idx = RECORDING_MODES
        .iter()
        .position(|&m| m == cfg.mode)
        .unwrap_or(0);
    let qual_idx = RECORDING_QUALITIES
        .iter()
        .position(|&q| q == cfg.quality)
        .unwrap_or(1);
    let buf_min = cfg.buffer_minutes.clamp(5, 120);
    let shown_mode = cfg.mode;
    let buf_frac = f32::from(buf_min.saturating_sub(5)) / 115.0;

    let mut out = Vec::new();
    out.push(Row::Info { label: t!("Game Recording").into(), value: recording_status });
    out.extend([
        choice(
            "rec-mode",
            t!("Recording mode"),
            t!("Off stops capture. Background records this screen until stopped or Aurora exits. Clips stay on this device."),
            recording_mode_label(cfg.mode).to_string(),
            mode_idx == 0,
            mode_idx + 1 >= RECORDING_MODES.len(),
            menu_step(RECORDING_MODES.map(recording_mode_label), Some(mode_idx), |_, f, _, change| {
                let target = crate::bigpicture::recording_identity(f.app)
                    .filter(|launch| !f.app.recording_private_surface()
                        && f.app.recording_ui.matches_session(launch.0, f.app.state.launch_epoch, Some(*launch)))
                    .and_then(|launch| f.app.recording_ui.target(Some(launch)));
                let mut mgr = recording::RecordingManager::global()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let mut next_cfg = mgr.config().clone();
                next_cfg.mode = match change {
                     ChoiceChange::Step(delta) => super::step_recording_mode(next_cfg.mode, delta),
                     ChoiceChange::Pick(i) => {
                         let Some(&picked) = RECORDING_MODES.get(i) else { return };
                         picked
                     }
                 };
                let result = mgr.update_config_detailed(next_cfg);
                if let Some(message) = recording_mode_feedback(result, || mgr.scoped_settings_status(target).to_owned()) {
                    f.actions.push(Action::Toast(message));
                }
            }),
        ),
        slider_choice(
            "rec-buffer-min",
            &t!("Background retention preference ({min} min)", min = buf_min),
            t!("Applies to the next authorization. It can shorten but cannot extend the current authorization."),
            t!("{n} min", n = buf_min),
            buf_min <= 5,
            buf_min >= 120,
            buf_frac,
            step_act(move |_, f, _, delta| {
                let mut mgr = recording::RecordingManager::global()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let saved = mgr.config().clone();
                if saved.mode != shown_mode || saved.buffer_minutes != buf_min {
                    f.actions.push(Action::Toast(t!("Recording state changed").into()));
                    return;
                }
                if let Err(error) = change_recording_buffer_preference(&saved, delta, |next| {
                    mgr.update_config(next)
                }) {
                    f.actions.push(Action::Toast(error.to_string()));
                }
            }),
        ),
        recording_height_row(&cfg),
        recording_hardware_row(cfg.allow_hardware_encoding, hardware_available, encoder_readback),
        choice(
            "rec-quality",
            t!("Recording quality"),
            t!("Encoder bitrate preset for local H.264/HEVC clips."),
            recording_quality_label(cfg.quality).to_string(),
            qual_idx == 0,
            qual_idx + 1 >= RECORDING_QUALITIES.len(),
            menu_step(RECORDING_QUALITIES.map(recording_quality_label), Some(qual_idx), move |_, f, _, change| {
                let mut mgr = recording::RecordingManager::global()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let mut next_cfg = mgr.config().clone();
                if next_cfg.mode != shown_mode || next_cfg.quality != RECORDING_QUALITIES[qual_idx] {
                    f.actions.push(Action::Toast(t!("Recording state changed").into()));
                    return;
                }
                let quality = match change {
                    ChoiceChange::Step(delta) => super::step_recording_quality(next_cfg.quality, delta),
                    ChoiceChange::Pick(i) => {
                        let Some(&choice) = RECORDING_QUALITIES.get(i) else { return };
                        choice
                    }
                };
                if quality == next_cfg.quality {
                    return;
                }
                next_cfg.quality = quality;
                if let Err(e) = mgr.update_config(next_cfg) { f.actions.push(Action::Toast(e.to_string())); }
            }),
        ),
        recording_storage_row(&cfg),
    ]);
    super::SettingsPageLayout::append_recording_bindings(&mut out, f.app, viewer, cfg.mode != recording::RecordingMode::Off);
    #[cfg(target_os = "linux")]
    out.extend(recording_recovery_rows(bp, f, ctx));
    out
}

#[cfg(test)]
mod w40_recording_retention_tests {
    use super::*;
    use recording::{RecordingCapabilityReadback, RecordingReadbackPhase, RecordingScope};
    use std::cell::Cell;

    #[test]
    fn w52_rec_recovery_preview_rejects_relogin_private_return_and_other_view() {
        let scope = RecordingRecoveryScope { account: 77, login: 1, launch_epoch: 8,
            page_epoch: 2, viewport: egui::ViewportId::ROOT };
        assert!(scope.continues(Some(scope), 12, 11));
        assert!(!scope.continues(Some(scope), 13, 11));
        assert!(!scope.continues(Some(scope), 10, 11));
        for different in [
            RecordingRecoveryScope { account: 78, ..scope },
            RecordingRecoveryScope { login: 2, ..scope },
            RecordingRecoveryScope { page_epoch: 3, ..scope },
            RecordingRecoveryScope { launch_epoch: 9, ..scope },
            RecordingRecoveryScope { viewport: egui::ViewportId(egui::Id::new("other-window")), ..scope },
        ] {
            assert!(!scope.continues(Some(different), 12, 11));
        }
        assert!(!scope.continues(None, 12, 11));

        #[cfg(target_os="linux")]
        {
            use recording::RecordingRecoveryPreview as R;
            let partial=recording_recovery_status(R { incomplete:true,..Default::default() });
            assert_eq!(partial,t!("Recording recovery check is incomplete"));
            assert!(!partial.contains(t!("No verified interrupted recording was found")));
            let complete=recording_recovery_status(R::default());
            assert_eq!(complete,t!("No verified interrupted recording was found"));
            let found=recording_recovery_status(R { review:1,incomplete:true,..Default::default() });
            assert!(found.contains(t!("Recording recovery check is incomplete")));
            let expected=t!("{count} interrupted recording(s) need verification",count=1).to_string();
            assert!(found.contains(expected.as_str()));
        }
    }

    #[test]
    fn w52_recording_hardware_toggle_admits_only_the_presented_live_preference() {
        for (shown, saved, cap) in [
            (true, false, Some(true)), (false, true, Some(true)),
            (false, false, None), (true, true, Some(false)),
        ] {
            assert!(change_recording_hardware(shown, saved, cap, |_| panic!("stale choice wrote")).is_err());
        }
        for shown in [true, false] {
            let mut written = None;
            change_recording_hardware(shown, shown, Some(true), |next| {
                written = Some(next);
                Ok(())
            }).unwrap();
            assert_eq!(written, Some(!shown));
        }
    }

    #[test]
    fn w52_recording_height_is_independent_of_quality_and_rejects_stale_choices() {
        use recording::RecordingMode::{Background, Manual};
        let heights = [0, 1440, 1200, 1080, 800, 720, 480];
        for (i, height) in heights.into_iter().enumerate() {
            let cfg = recording::RecordingConfig { mode: Manual, max_height: height,
                buffer_minutes: 45, quality: recording::RecordingQuality::High, ..Default::default() };
            let Row::Choice { step, value, at_start, at_end, .. } = recording_height_row(&cfg)
                else { panic!("missing recording height selector") };
            let menu = step.menu.unwrap();
            assert_eq!(menu.selected, Some(i));
            assert_eq!(menu.entries.len(), heights.len());
            assert_eq!(value, menu.entries[i].1);
            assert_eq!((at_start, at_end), (i == 0, i == 6));
            let shown = (Manual, height);
            for (change, index) in [(ChoiceChange::Step(-1), i.saturating_sub(1)),
                (ChoiceChange::Step(1), (i + 1).min(6)), (ChoiceChange::Pick(4), 4),
                (ChoiceChange::Pick(99), i)] {
                let mut written = None;
                change_recording_height(shown, &cfg, change, |next| { written = Some(next); Ok(()) }).unwrap();
                assert_eq!(written, (i != index).then(|| recording::RecordingConfig {
                    max_height: heights[index], ..cfg.clone()
                }));
            }
            for stale in [(Background, height), (Manual, heights[(i + 1) % 7])] {
                assert!(change_recording_height(stale, &cfg, ChoiceChange::Pick(3),
                    |_| panic!("stale height picker wrote")).is_err());
            }
        }
    }

    #[test]
    fn w52_left_right_reach_the_adjacent_preset_from_every_valid_saved_value() {
        for (steps, step) in [
            (&RECORDING_BUFFER_STEPS_MIN, step_recording_buffer_minutes as fn(u16, i32) -> u16),
            (&RECORDING_STORAGE_STEPS_GB, step_recording_storage_gb),
        ] {
            for value in steps[0]..=*steps.last().unwrap() {
                let left = steps.iter().copied().rev().find(|&n| n < value).unwrap_or(value);
                let right = steps.iter().copied().find(|&n| n > value).unwrap_or(value);
                assert_eq!(step(value, -1), left);
                assert_eq!(step(value, 0), value);
                assert_eq!(step(value, 1), right);
            }
        }
    }

    fn scope() -> RecordingScope {
        RecordingScope { account: 42, app_id: 7, session: 3, output: "Synthetic-1".into() }
    }

    fn readback(ms: u64) -> RecordingCapabilityReadback {
        RecordingCapabilityReadback {
            phase: RecordingReadbackPhase::Healthy { started_unix_secs: 123 },
            sealed_replay_ms: Some(ms),
        }
    }

    fn value(row: Row) -> String {
        match row {
            Row::Info { value, .. } => value,
            _ => panic!("retention readback must be informational"),
        }
    }

    #[test]
    fn preference_edits_do_not_stand_in_for_current_retention() {
        let mut saved = recording::RecordingConfig { buffer_minutes: 30, ..Default::default() };
        let target = scope();
        let retained = Cell::new(1_800_000);
        let observe = || value(recording_retained_replay_row(Some(&target), |asked| {
            assert_eq!(asked, &target);
            Some(readback(retained.get()))
        }));
        for expected in [45, 60] {
            change_recording_buffer_preference(&saved.clone(), 1, |next| {
                saved = next;
                Ok(())
            }).unwrap();
            assert_eq!(saved.buffer_minutes, expected);
            assert_eq!(observe(), "30:00");
        }

        let err = change_recording_buffer_preference(&saved, -1, |_| {
            Err(std::io::Error::other("synthetic write failed"))
        }).unwrap_err();
        assert_eq!(err.to_string(), "synthetic write failed");
        assert_eq!(saved.buffer_minutes, 60);
        assert_eq!(observe(), "30:00");

        for expected in [45, 30, 15] {
            change_recording_buffer_preference(&saved.clone(), -1, |next| {
                saved = next;
                Ok(())
            }).unwrap();
            assert_eq!(saved.buffer_minutes, expected);
        }
        assert_eq!(observe(), "30:00", "no new backend evidence yet");
        retained.set(899_250);
        assert_eq!(observe(), "14:59.250");
    }

    #[test]
    fn current_retention_distinguishes_zero_unknown_and_no_authorization() {
        let target = scope();
        let old = RecordingScope { session: target.session - 1, ..target.clone() };
        assert_eq!(value(recording_retained_replay_row(Some(&target), |asked| {
            (asked == &old).then(|| readback(1_800_000))
        })), t!("Unknown"));
        assert_eq!(value(recording_retained_replay_row(None, |_| {
            panic!("no current scope must not query the backend")
        })), t!("No authorized game recording session"));
        assert_eq!(value(recording_retained_replay_row(Some(&target), |_| Some(readback(0)))), "00:00");
        assert_eq!(value(recording_retained_replay_row(Some(&target), |_| {
            Some(RecordingCapabilityReadback {
                phase: RecordingReadbackPhase::Idle,
                sealed_replay_ms: Some(0),
            })
        })), t!("Unavailable"));
        for ms in [0,29_999] {
            assert_eq!(value(recording_retained_replay_row(Some(&target), |_| Some(RecordingCapabilityReadback {
                phase:RecordingReadbackPhase::RebuildingGameAudio,sealed_replay_ms:Some(ms)
            }))),t!("Rebuilding game audio. Saving needs a new complete 30-second window."));
        }
        for (reason,label) in [
            ("game playback changed audio output",t!("Game audio output changed. Restore it and review recording again, or choose video only.")),
            ("game playback is muted",t!("Game audio is muted. Unmute it and review recording again, or choose video only.")),
            ("fixture private detail",t!("Recording source unavailable")),
        ] {
            assert_eq!(value(recording_retained_replay_row(Some(&target), |_| Some(RecordingCapabilityReadback {
                phase:RecordingReadbackPhase::Failed{reason},sealed_replay_ms:Some(0)
            }))),label);
        }
    }
}

pub(super) fn load_audio_prefs_from_disk() -> audio_mixer::AudioUiPrefs {
    audio_mixer::AudioUiPrefs::load_from_disk()
}

/// Shared by the settings rows that apply their live value before saving.
pub(super) fn report_settings_save(
    area: &'static str, result: std::io::Result<()>, emit: impl FnOnce(Action),
) {
    if let Err(err) = result {
        tracing::warn!(area, kind = ?err.kind(), "failed to persist settings");
        emit(Action::Toast(t!("Settings applied for this session, but failed to save to disk.").into()));
    }
}

pub(super) fn save_settings_json(
    path: &std::path::Path, json: serde_json::Result<String>,
) -> std::io::Result<()> {
    let json = json.map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    save_json_atomic(path, &json)
}

fn save_audio_prefs_to_path(
    path: &std::path::Path, prefs: &audio_mixer::AudioUiPrefs,
) -> std::io::Result<()> {
    save_settings_json(path, prefs.to_json_string())
}

pub(super) fn save_audio_prefs_to_disk(prefs: &audio_mixer::AudioUiPrefs) -> std::io::Result<()> {
    save_audio_prefs_to_path(&audio_mixer::AudioUiPrefs::default_path(), prefs)
}

#[cfg(test)]
pub(super) fn check_settings_save_receipt(
    area: &'static str, save: impl Fn(&std::path::Path) -> std::io::Result<()>,
    check_saved: impl FnOnce(&str),
) {
    let dir = tempfile::tempdir().unwrap();
    // A regular file cannot host a child even under administrator/root.
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"unchanged").unwrap();
    let mut actions = Vec::new();
    report_settings_save(area, save(&blocker.join("prefs.json")), |a| actions.push(a));
    assert!(matches!(actions.as_slice(), [Action::Toast(message)]
        if message == t!("Settings applied for this session, but failed to save to disk.")));
    assert_eq!(std::fs::read(blocker).unwrap(), b"unchanged");

    let good = dir.path().join("prefs.json");
    report_settings_save(area, save(&good), |_| panic!("successful save emitted a warning"));
    check_saved(&std::fs::read_to_string(good).unwrap());
}

#[test]
fn audio_save_failure_warns_without_rolling_back_the_session() {
    let prefs = audio_mixer::AudioUiPrefs { max_safe_volume_pct: 80, ..Default::default() };
    check_settings_save_receipt("audio", |p| save_audio_prefs_to_path(p, &prefs), |json| {
        assert_eq!(audio_mixer::AudioUiPrefs::from_json_str(json).unwrap().max_safe_volume_pct, 80);
    });
    assert_eq!(prefs.max_safe_volume_pct, 80);
}

#[test]
fn serialization_failure_returns_invalid_data_without_touching_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prefs.json");
    std::fs::write(&path, b"existing").unwrap();
    let invalid = serde_json::from_str::<String>("{");
    assert_eq!(save_settings_json(&path, invalid).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(std::fs::read(path).unwrap(), b"existing");
}

// Recording sliders represent persistent limits, not cyclic menu choices. Row
// activation and focus changes are deliberately not value-editing inputs.
pub(super) fn recording_slider_input_delta(
    dir: Option<Dir>,
    pending: Option<i32>,
    arrow_taps: (bool, bool),
    at_limits: (bool, bool),
) -> Option<i32> {
    if matches!(dir, Some(Dir::Up | Dir::Down)) {
        return None;
    }
    let step = match (arrow_taps, dir, pending) {
        ((true, false), _, _) | ((false, false), Some(Dir::Left), Some(-1)) => -1,
        ((false, true), _, _) | ((false, false), Some(Dir::Right), Some(1)) => 1,
        _ => return None,
    };
    match (step, at_limits) {
        (-1, (true, _)) | (1, (_, true)) => None,
        _ => Some(step),
    }
}

pub(super) fn recording_mode_label(mode: recording::RecordingMode) -> &'static str {
    match mode {
        recording::RecordingMode::Off => t!("Off"),
        recording::RecordingMode::Manual => t!("Manual recording"),
        recording::RecordingMode::Background => t!("Background recording"),
    }
}

pub(super) fn recording_quality_label(quality: recording::RecordingQuality) -> &'static str {
    match quality {
        recording::RecordingQuality::Low => t!("Low"),
        recording::RecordingQuality::Medium => t!("Normal"),
        recording::RecordingQuality::High => t!("High"),
    }
}


static AUDIO_SETTINGS_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
struct AudioSettingsPending;

#[cfg(target_os = "linux")]
impl Drop for AudioSettingsPending {
    fn drop(&mut self) {
        AUDIO_SETTINGS_PENDING.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_os = "linux")]
fn settings_audio_peer() -> Option<(String, u64, u64)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let runtime = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    if !runtime.is_absolute() { return None; }
    let root = std::fs::symlink_metadata(&runtime).ok()?;
    let socket = runtime.join("pulse").join("native");
    let meta = std::fs::symlink_metadata(&socket).ok()?;
    if !root.is_dir() || !meta.file_type().is_socket() || meta.uid() != root.uid() { return None; }
    // Do not honor inherited remote PULSE_SERVER/PULSE_CLIENTCONFIG routing.
    let address = format!("unix:{}", socket.to_str()?);
    Some((address, meta.dev(), meta.ino()))
}

#[cfg(target_os = "linux")]
async fn settings_audio_pactl(peer: &str, args: &[&str]) -> Option<String> {
    let owned = [String::from("--server"), peer.to_owned()].into_iter()
        .chain(args.iter().map(|word| (*word).to_owned())).collect::<Vec<_>>();
    // Audio commands are a fixed argv path, never a shell. Suppress raw process
    // stderr and graph details from UI receipts.
    host_output("pactl", &owned).await.ok()
}

/// Derive Bluetooth details from the very same JSON cards response that
/// supplied the typed Card nodes. Never carry a field over from an older
/// snapshot or attach a separately queried card with the same display name.
#[cfg(any(test, target_os = "linux"))]
fn settings_audio_bluetooth_cards(raw: &str, nodes: &[SettingsAudioNode]) -> Vec<audio_mixer::BluetoothAudioCardInfo> {
    use audio_mixer::{BluetoothAudioCardInfo, BluetoothAudioCardProfileOption, BluetoothAudioCodec};
    if raw.len() > 4 * 1024 * 1024 { return Vec::new(); }
    let Ok(rows) = serde_json::from_str::<Vec<serde_json::Value>>(raw) else { return Vec::new(); };
    let mut cards = Vec::new();
    for node in nodes.iter().filter(|n| n.target.kind == SettingsAudioKind::Card && n.target.serial != 0) {
        let target = &node.target;
        let mut names = rows.iter().filter(|row| row["name"].as_str() == Some(target.name.as_str()));
        let Some(row) = names.next() else { continue; };
        if names.next().is_some() || row["index"].as_u64() != Some(u64::from(target.index)) { continue; }
        let properties = &row["properties"];
        let prop = |key: &str| properties.get(key).and_then(serde_json::Value::as_str);
        let serial = properties["object.serial"].as_u64().or_else(|| prop("object.serial")?.parse().ok());
        if serial != Some(target.serial)
            || !(target.name.starts_with("bluez_card.") || prop("device.api") == Some("bluez5"))
        {
            continue;
        }
        let Some(active_profile) = node.active_profile.as_ref() else { continue; };
        let label = |s: &str| s.chars().filter(|c| !c.is_control()).take(120).collect::<String>();
        let device_name = ["api.bluez5.alias", "device.description", "device.alias"]
            .into_iter().find_map(|key| prop(key).filter(|s| !s.trim().is_empty()))
            .map(label).filter(|s| !s.is_empty()).unwrap_or_else(|| node.label.clone());
        let codec = ["api.bluez5.codec", "bluetooth.codec", "bluez5.codec"].into_iter()
            .find_map(|key| prop(key).map(BluetoothAudioCodec::parse).filter(|c| *c != BluetoothAudioCodec::Unknown))
            .unwrap_or_else(|| BluetoothAudioCodec::parse(active_profile));
        let mut profiles = Vec::new();
        for name in &node.profiles {
            let entry = row["profiles"].get(name.as_str()).or_else(|| row["profiles"].as_array()?
                .iter().find(|entry| entry["name"].as_str() == Some(name.as_str())));
            let Some(entry) = entry else { continue; };
            let description = label(entry["description"].as_str().unwrap_or(name));
            let low = name.to_ascii_lowercase();
            profiles.push(BluetoothAudioCardProfileOption {
                name: name.clone(), description, available: true, is_a2dp: low.contains("a2dp"),
                is_headset: low.contains("headset") || low.contains("hfp") || low.contains("hsp"),
            });
        }
        cards.push(BluetoothAudioCardInfo {
            card_name: target.name.clone(), device_name, active_profile: active_profile.clone(),
            active_codec: codec, profiles,
        });
    }
    cards
}

// Read metadata on the current owner's canonical private runtime only. Do not
// inherit a remote PIPEWIRE_REMOTE, host PATH, or arbitrary client config.
#[cfg(target_os = "linux")]
fn settings_wire_peer(pulse: SettingsAudioServer) -> Option<(std::path::PathBuf, (u64,u64))> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let uid = unsafe { libc::geteuid() };
    let runtime = std::path::PathBuf::from(format!("/run/user/{uid}"));
    if std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?) != runtime { return None; }
    let root = std::fs::symlink_metadata(&runtime).ok()?;
    let pulse_dir = std::fs::symlink_metadata(runtime.join("pulse")).ok()?;
    let native = std::fs::symlink_metadata(runtime.join("pipewire-0")).ok()?;
    let pul = std::fs::symlink_metadata(runtime.join("pulse/native")).ok()?;
    if !root.is_dir() || root.uid() != uid || root.mode() & 0o077 != 0
        || !pulse_dir.is_dir() || pulse_dir.uid() != uid || !pul.file_type().is_socket() || pul.uid() != uid
        || (pul.dev(), pul.ino()) != (pulse.socket_device, pulse.socket_inode)
        || !native.file_type().is_socket() || native.uid() != uid { return None; }
    Some((runtime,(native.dev(),native.ino())))
}

#[cfg(target_os = "linux")]
async fn settings_wire_snapshot_tool(runtime: &std::path::Path, tool: &'static str, args: &[&str], max: usize)
    -> Option<Vec<u8>> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut child = tokio::process::Command::new(tool).env_clear().env("LC_ALL","C")
            .env("XDG_RUNTIME_DIR",runtime).env("PIPEWIRE_RUNTIME_DIR",runtime).env("PIPEWIRE_REMOTE","pipewire-0")
            .args(args).stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped()).kill_on_drop(true).spawn().ok()?;
        let mut bytes = vec![];
        child.stdout.take()?.take(max as u64 + 1).read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > max || !child.wait().await.ok()?.success() { return None; }
        Some(bytes)
    }).await.ok()?
}

// Do not guess a minimum version or use the mutating command to probe it.
// Only an unchanged, system-owned executable may provide the capability.
#[cfg(target_os = "linux")]
fn settings_wpctl_stamp() -> Option<audio_mixer::WpctlBinaryStamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata("/usr/bin/wpctl").ok()?;
    if !m.is_file() || m.uid() != 0 || m.mode() & 0o022 != 0 || m.mode() & 0o111 == 0 { return None; }
    Some((m.dev(),m.ino(),m.size(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec()))
}

#[cfg(target_os = "linux")]
async fn settings_wire_observe(server: SettingsAudioServer)
    -> Option<(Vec<u8>, String, (u64,u64), Option<(String,audio_mixer::WpctlBinaryStamp)>)> {
    let (runtime, socket) = settings_wire_peer(server)?;
    let stamp = settings_wpctl_stamp();
    let (dump, status, help) = tokio::join!(
        settings_wire_snapshot_tool(&runtime,"/usr/bin/pw-dump",&[],4*1024*1024),
        settings_wire_snapshot_tool(&runtime,"/usr/bin/wpctl",&["status","-n"],1024*1024),
        async {
            if stamp.is_none() { return None; }
            // No subcommand here; global help cannot clear any preference.
            settings_wire_snapshot_tool(&runtime,"/usr/bin/wpctl",&["--help"],64*1024).await
        },
    );
    if settings_wire_peer(server) != Some((runtime,socket)) { return None; }
    let capability = stamp.filter(|s| settings_wpctl_stamp() == Some(*s))
        .zip(help.and_then(|bytes| String::from_utf8(bytes).ok()))
        .map(|(stamp,help)| (help,stamp));
    Some((dump?, String::from_utf8(status?).ok()?, socket, capability))
}

#[cfg(target_os = "linux")]
async fn settings_audio_sample() -> Result<SampledAudio, AudioSampleError> {
    settings_audio_sample_for(false).await
}

#[cfg(target_os = "linux")]
async fn settings_audio_sample_for(game_input: bool) -> Result<SampledAudio, AudioSampleError> {
    use AudioSampleError::{ScopeChanged, Unavailable};
    use SettingsAudioKind::*;
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let output_epoch=super::super::system::Controls::settings_output_epoch();
    let (peer, dev, ino) = settings_audio_peer().ok_or(ScopeChanged)?;
    let first = settings_audio_pactl(&peer, &["info"]).await.ok_or(Unavailable)?;
    let info = audio_mixer::settings_audio_server_info(&first).ok_or(Unavailable)?;
    let server = SettingsAudioServer { cookie: info.0, socket_device: dev, socket_inode: ino };
    let (outputs, inputs, streams, cards, captures, native_policy) = tokio::join!(
        settings_audio_pactl(&peer, &["--format=json", "list", "sinks"]),
        settings_audio_pactl(&peer, &["--format=json", "list", "sources"]),
        settings_audio_pactl(&peer, &["--format=json", "list", "sink-inputs"]),
        settings_audio_pactl(&peer, &["--format=json", "list", "cards"]),
        settings_audio_pactl(&peer, &["--format=json", "list", "source-outputs"]),
        settings_wire_observe(server),
    );
    let second = settings_audio_pactl(&peer, &["info"]).await.ok_or(Unavailable)?;
    if info != audio_mixer::settings_audio_server_info(&second).ok_or(Unavailable)?
        || settings_audio_peer().as_ref() != Some(&(peer, dev, ino)) {
        return Err(ScopeChanged);
    }
    // Stamp when the authoritative read has finished, before parsing/publishing
    // and never when the UI later happens to drain the channel.
    let observed_at = Instant::now();
    let mut nodes = audio_mixer::settings_audio_nodes(outputs.as_deref().ok_or(Unavailable)?, Output, server, info.1).ok_or(Unavailable)?;
    nodes.extend(audio_mixer::settings_audio_nodes(inputs.as_deref().ok_or(Unavailable)?, Input, server, info.2).ok_or(Unavailable)?);
    nodes.extend(audio_mixer::settings_audio_nodes(streams.as_deref().ok_or(Unavailable)?, Stream, server, None).ok_or(Unavailable)?);
    let bt_cards = if let Some(raw) = cards.as_deref()
        && let Some(cards) = audio_mixer::settings_audio_nodes(raw, Card, server, None)
    {
        let bt = settings_audio_bluetooth_cards(raw, &cards);
        nodes.extend(cards);
        bt
    } else {
        Vec::new()
    };
    let captures_idle = captures.and_then(|raw| {
        if raw.len() > 4 * 1024 * 1024 { return None; }
        serde_json::from_str::<Vec<serde_json::Value>>(&raw).ok().map(|rows| rows.is_empty())
    });
    // In-game input requires both Pulse and native PipeWire capture to be idle.
    // The running Settings/launcher and output paths retain their original policy.
    let captures_idle = if game_input {
        game_input_use::capture_idle(captures_idle, native_policy.as_ref().map(|(dump, ..)| dump.as_slice()))
    } else { captures_idle };
    let mut verified = SettingsAudioSnapshot { server, nodes, captures_idle, policy: None };
    verified.policy = native_policy.and_then(|(dump,status,socket,capability)| {
        let mut policy = audio_mixer::settings_route_policy(&dump,&status,socket,&verified)?;
        if let Some((help,stamp)) = capability {
            policy.observe_clear_capability(&help,&status,stamp);
        }
        Some(policy)
    });
    let routes = AudioRouteIdentity {
        server, names: [info.1.map(str::to_owned), info.2.map(str::to_owned)],
        defaults: [Output, Input].map(|kind| verified.current(kind).map(|row| row.target.clone())),
    };
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let (output_ports,output_epoch)={
        use super::super::system::Controls;
        let stable=(Controls::settings_output_epoch()==output_epoch).then_some(output_epoch);
        let ports=if stable.is_some() {
            let raw=outputs.as_deref().ok_or(Unavailable)?;
            verified.nodes.iter().filter(|node|node.target.kind==Output)
                .filter_map(|node|Controls::settings_output_port(raw,&node.target)
                    .map(|port|(node.target.clone(),port))).collect()
        }else{Vec::new()};
        (ports,stable)
    };
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    let (output_ports,output_epoch)=(Vec::new(),None);
    Ok(SampledAudio { observed_at, graph: AudioGraph {
        verified, routes, output_ports, output_epoch, bt_cards
    } })
}

impl AudioRouteIdentity {
    #[cfg(any(test, target_os = "linux"))]
    fn confirms_clear(&self, after: &Self, previous: &SettingsAudioTarget) -> bool {
        let Some(index) = SettingsRoutePolicy::index(previous.kind) else { return false; };
        self.server == after.server && self.defaults[index].as_ref() == Some(previous)
            && after.defaults[index].as_ref().is_some_and(|target|
                target.server == self.server && after.names[index].as_deref() == Some(target.name.as_str()))
            && self.defaults[1-index] == after.defaults[1-index]
            && self.names[1-index] == after.names[1-index]
    }

    #[cfg(any(test, target_os = "linux"))]
    fn confirms(&self, after: &Self, request: &SettingsAudioRequest) -> bool {
        if self.server != after.server { return false; }
        match &request.edit {
            SettingsAudioEdit::Route { .. } | SettingsAudioEdit::Pin { .. } => {
                let index = match request.target.kind {
                    SettingsAudioKind::Output => 0,
                    SettingsAudioKind::Input => 1,
                    _ => return false,
                };
                after.defaults[index].as_ref() == Some(&request.target)
                    && after.names[index].as_deref() == Some(request.target.name.as_str())
                    && self.defaults[1 - index] == after.defaults[1 - index]
                    && self.names[1 - index] == after.names[1 - index]
            }
            SettingsAudioEdit::FollowDefault { .. } => self.confirms_clear(after, &request.target),
            // Profile changes may legitimately replace both defaults. The
            // existing typed request confirms the exact originating card.
            SettingsAudioEdit::Profile { .. } => true,
            _ => self == after,
        }
    }
}

#[cfg(target_os = "linux")]
async fn settings_audio_execute(
    request: &SettingsAudioRequest, expected: &AudioRouteIdentity, visit_live: &std::sync::atomic::AtomicBool,
    output_guard:Option<&SettingsOutputWriteGuard>,
    game_invocation: Option<(&std::sync::atomic::AtomicBool,u64,Instant)>,
    input_idle: Option<&std::sync::atomic::AtomicBool>,
    drawn_at: Instant,
) -> Result<SampledAudio, ()> {
    use std::sync::atomic::Ordering;
    let game_input = game_invocation.is_some() && request.target.kind == SettingsAudioKind::Input;
    let output_gain = request.target.kind == SettingsAudioKind::Output
        && matches!(&request.edit, SettingsAudioEdit::Gain { .. });
    // Mono changes the graph independently of the Settings writer. Do not
    // carry an old gain intent over even a completed A->B->A cutover.
    let live = || visit_live.load(Ordering::Acquire)
        && (!output_gain || audio_mixer::mono::mixer_read_current(drawn_at))
        && (!game_input || input_idle.is_some_and(|ticket| ticket.load(Ordering::Acquire))
            && recording::RecordingManager::qam_input_route_idle())
        && game_invocation.is_none_or(|(lease,wake,deadline)|lease.load(Ordering::Acquire)
            && current_wake_epoch()==wake&&Instant::now()<deadline);
    let _writer = AUDIO_JOB.try_lock().map_err(|_| ())?;
    if !live() { return Err(()); }
    let before = settings_audio_sample_for(game_input).await.map_err(|_| ())?;
    if before.graph.routes != *expected || output_guard.is_some_and(|guard|!guard.matches_graph(&before.graph)) { return Err(()); }
    let mut receipt = audio_mixer::SettingsDeviceReceiptFence::default();
    if !receipt.observe(request, &before.graph.verified, &before.graph.verified, true) { return Err(()); }
    let clear = matches!(&request.edit, SettingsAudioEdit::FollowDefault { .. });
    let clear_args = if clear { Some(request.clear_default_if_fresh(&before.graph.verified).ok_or(())?) } else { None };
    let args = if clear { None } else { Some(request.command_if_fresh(&before.graph.verified).ok_or(())?) };
    let (peer, dev, ino) = settings_audio_peer().ok_or(())?;
    if (dev, ino) != (expected.server.socket_device, expected.server.socket_inode) { return Err(()); }
    let last_info = settings_audio_pactl(&peer, &["info"]).await.ok_or(())?;
    let (cookie, sink, source) = audio_mixer::settings_audio_server_info(&last_info).ok_or(())?;
    if cookie != expected.server.cookie
        || [sink, source] != [expected.names[0].as_deref(), expected.names[1].as_deref()]
        || settings_audio_peer().as_ref() != Some(&(peer.clone(), dev, ino))
        || !live() {
        return Err(());
    }
    if let SettingsAudioEdit::Pin { policy, ceiling, .. }
        | SettingsAudioEdit::FollowDefault { policy, ceiling, .. } = &request.edit {
        if settings_wire_peer(expected.server).map(|(_, s)| s) != Some(policy.socket) { return Err(()); }
        if request.target.kind == SettingsAudioKind::Output
            && audio_mixer::AudioUiPrefs::load_from_disk().max_safe_volume_pct < *ceiling { return Err(()); }
    }
    // One write, no fallback to another namespace, no replay on timeout. A
    // separate CLI connection cannot make the preceding check an atomic CAS;
    // the successful receipt always requires matching server/object readback.
    if !live() { return Err(()); }
    if let Some(clear_args) = clear_args {
        let SettingsAudioEdit::FollowDefault { policy, ceiling, .. } = &request.edit else { return Err(()); };
        let (runtime, socket) = settings_wire_peer(expected.server).ok_or(())?;
        if socket != policy.socket || policy.clear_binary().is_none()
            || settings_wpctl_stamp() != policy.clear_binary() { return Err(()); }
        // Recheck the native capability/manager and both routes immediately
        // before the one directional command, under the existing visit and job lock.
        let final_before = settings_audio_sample_for(game_input).await.map_err(|_| ())?;
        if final_before.graph.routes != *expected
            || output_guard.is_some_and(|guard|!guard.matches_graph(&final_before.graph))
            || request.clear_default_if_fresh(&final_before.graph.verified) != Some(clear_args)
            || settings_wire_peer(expected.server) != Some((runtime.clone(),socket))
            || settings_wpctl_stamp() != policy.clear_binary()
            || request.target.kind == SettingsAudioKind::Output
                && audio_mixer::AudioUiPrefs::load_from_disk().max_safe_volume_pct < *ceiling
            || output_guard.is_some_and(|guard|!guard.epoch_current())
            || !live() { return Err(()); }
        settings_wire_snapshot_tool(&runtime,"/usr/bin/wpctl",&clear_args,64*1024).await.ok_or(())?;
        if settings_wire_peer(expected.server) != Some((runtime,socket))
            || settings_wpctl_stamp() != policy.clear_binary() { return Err(()); }
    } else {
        // One bounded last pure native read, no fallback target. The
        // existing separate-CLI non-atomic limitation still applies.
        if let Some(guard)=output_guard {
            let raw=settings_audio_pactl(&peer,&["--format=json","list","sinks"]).await.ok_or(())?;
            let info=settings_audio_pactl(&peer,&["info"]).await.ok_or(())?;
            let (cookie,sink,source)=audio_mixer::settings_audio_server_info(&info).ok_or(())?;
            if cookie!=expected.server.cookie
                || [sink,source]!=[expected.names[0].as_deref(),expected.names[1].as_deref()]
                || settings_audio_peer().as_ref()!=Some(&(peer.clone(),dev,ino))
                || !guard.matches_raw(&raw) || !live() {return Err(());}
        }
        let args = args.ok_or(())?;
        if game_invocation.is_some() && request.target.kind == SettingsAudioKind::Input {
            // The game-side input direction is particularly sensitive:
            // verify capture-idle, exact selected source and mute again at
            // the final read boundary before the only route command.
            let last = settings_audio_sample_for(game_input).await.map_err(|_| ())?;
            if last.graph.routes != *expected
                || request.command_if_fresh(&last.graph.verified).as_ref() != Some(&args)
                || settings_audio_peer().as_ref() != Some(&(peer.clone(), dev, ino))
                || !live() { return Err(()); }
            if let SettingsAudioEdit::Pin { policy, .. } = &request.edit {
                if settings_wire_peer(expected.server).map(|(_, s)| s) != Some(policy.socket) { return Err(()); }
            }
        }
        if !live() { return Err(()); }
        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        settings_audio_pactl(&peer, &refs).await.ok_or(())?;
    }
    for attempt in 0..5 {
        if !live() { return Err(()); }
        let after = settings_audio_sample_for(game_input).await.map_err(|_| ())?;
        if !live() { return Err(()); }
        if before.graph.observe_device_receipt(&after.graph, request, &mut receipt)?
            && output_guard.is_none_or(|guard|guard.matches_requested(&after.graph)) {
            return Ok(after);
        }
        if attempt != 4 { tokio::time::sleep(Duration::from_millis(120)).await; }
    }
    Err(())
}

fn submit_settings_audio(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, drawn: Option<AudioTicket>,
    request: SettingsAudioRequest,
) {
    if bp.page() != Page::Settings || bp.settings.section != AUDIO || f.app.demo || settings_managed_audio_busy(bp) {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;
        let key = AudioVisitKey::current(bp, f, ctx);
        let now = Instant::now();
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let managed_generation=Some(bp.sys_status.controls.settings_output_generation());
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let managed_generation=None;
        let readback = &mut bp.settings.audio_readback;
        readback.observe_visit(key, ctx.cumulative_frame_nr(), now);
        let Some(current) = readback.fresh(now).filter(|snapshot| Some(snapshot.ticket) == drawn) else { return; };
        let Some(graph)=current.graph.as_ref() else{return;};
        if matches!(&request.edit, SettingsAudioEdit::Pin { .. } | SettingsAudioEdit::FollowDefault { .. } | SettingsAudioEdit::Route { .. })
            && !native_audio_route_admits(&request, &graph.verified) { return; }
        let expected=graph.routes.clone();
        let drawn_at=current.ticket.started_at;
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let output_guard=if request.target.kind==SettingsAudioKind::Output {
            let strict_guard = graph.verified.current(SettingsAudioKind::Output)
                .and_then(|default| {
                    let epoch = graph.output_epoch?;
                    let current_port = graph.output_port(&default.target)?;
                    let requested_port = graph.output_port(&request.target)?;
                    if !bp.sys_status.can_set_volume || !bp.sys_status.controls.settings_output_matches(default,
                        Some(current_port), Some(epoch), current.ticket.output_generation, now) {
                        return None;
                    }
                    let lease = bp.sys_status.controls.settings_output_lease()?;
                    Some(SettingsOutputWriteGuard {
                        epoch, lease, current: default.target.clone(),
                        current_port: current_port.clone(),
                        requested: request.target.clone(),
                        requested_port: requested_port.clone(),
                    })
                });
            if let Some(guard) = strict_guard {
                Some(guard)
            } else if matches!(&request.edit,
                SettingsAudioEdit::Pin { policy, .. } if policy.includes(&request.target)
            ) || matches!(&request.edit,
                SettingsAudioEdit::Route { .. } if graph.verified.policy.as_ref().is_some_and(|p| p.includes(&request.target))
            ) {
                None
            } else {
                return;
            }
        }else{None};
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let output_guard:Option<SettingsOutputWriteGuard>=None;
        let Some(visit_live) = readback.visit.as_ref().map(|visit| visit.live.clone()) else { return; };
        if AUDIO_SETTINGS_PENDING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        let pending = AudioSettingsPending;
        // Starting a write fences an older probe without optimistic UI mutation.
        let Some(ticket) = readback.issue_with_output_generation(now,managed_generation) else { return; };
        let dock = if request.target.kind == SettingsAudioKind::Output
            && matches!(request.edit, SettingsAudioEdit::Route { .. } | SettingsAudioEdit::Pin { .. }) {
            capture_audio_dock(bp.settings.dock_revision)
        } else { None };
        let (tx, rx) = std::sync::mpsc::channel();
        readback.rx = Some(rx);
        ctx.request_repaint();
        let ctx = ctx.clone();
        f.app._rt.spawn(async move {
            let sample = settings_audio_execute(&request, &expected, &visit_live,output_guard.as_ref(),None,None,drawn_at).await.map_err(|_| AudioSampleError::Unavailable);
            let edit = if sample.is_ok() {
                let preferred_sink = (request.target.kind == SettingsAudioKind::Output
                    && matches!(request.edit, SettingsAudioEdit::Route { .. } | SettingsAudioEdit::Pin { .. })).then_some(request.target.name);
                AudioEditOutcome::Confirmed { preferred_sink, dock }
            } else {
                AudioEditOutcome::Unconfirmed
            };
            let packet = AudioProbeSnapshot::new(ticket, sample, Some(edit));
            let _ = tx.send(packet);
            drop(pending);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = (ctx, drawn, request); }
}

fn start_audio_probe(
    f: &Frame, ctx: egui::Context, ticket: AudioTicket,
) -> std::sync::mpsc::Receiver<AudioProbeSnapshot> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(target_os = "linux")]
    f.app._rt.spawn(async move {
        let sample = settings_audio_sample().await;
        let _ = tx.send(AudioProbeSnapshot::new(ticket, sample, None));
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    #[cfg(not(target_os = "linux"))]
    { let _ = f; let _ = tx.send(AudioProbeSnapshot::new(ticket, Err(AudioSampleError::Unavailable), None)); ctx.request_repaint(); }
    rx
}

#[cfg(test)]
mod w19_audio_freshness_tests {
    use super::*;

    fn visit(page_epoch: u64) -> AudioVisitKey {
        AudioVisitKey { page_epoch, viewport: egui::ViewportId::ROOT, owner: Some(42), login: 1 }
    }

    fn dock(revision: u64, generation: u64, connector: Option<&str>) -> AudioDockOrigin {
        let mut profile = dock_profile::DockStateMachine::with_defaults();
        if let Some(connector) = connector {
            let _ = profile.reconcile_hotplug(&[dock_profile::ExternalDisplayProbe {
                connector_id: connector.into(), connected: true,
                mode: Some(dock_profile::DisplayMode::new(1920, 1080, 60)), hdr_active: false,
            }]);
        }
        AudioDockOrigin { revision, generation, profile }
    }

    #[test]
    fn w28_audio_live_success_emits_only_one_distinct_persistence_outcome() {
        let origin = dock(1, 0, None);
        let confirmed = || AudioEditOutcome::Confirmed { preferred_sink: Some("fixture-sink".into()), dock: Some(origin.clone()) };
        let success = audio_edit_feedback(confirmed(), |sink, scope| {
            assert_eq!(sink, "fixture-sink");
            assert_eq!(scope, Some(origin.clone()));
            audio_save_feedback(Ok(()))
        });
        assert_eq!(success, AudioFeedback::Applied);
        let fail = audio_edit_feedback(confirmed(), |_, _| audio_save_feedback(
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "synthetic disk denial"))));
        assert_eq!(fail, AudioFeedback::LiveOnlySaveFailed);
        let changed = audio_edit_feedback(confirmed(), |_, _| AudioFeedback::LiveOnlyDockChanged);
        assert_eq!(changed, AudioFeedback::LiveOnlyDockChanged);
        let bad = audio_edit_feedback(AudioEditOutcome::Unconfirmed,
            |_, _| panic!("unconfirmed endpoint must not persist"));
        assert_eq!(bad, AudioFeedback::Unconfirmed);
        let non_route = audio_edit_feedback(AudioEditOutcome::Confirmed { preferred_sink: None, dock: None },
            |_, _| panic!("gain/mute/input does not change dock output preference"));
        assert_eq!(non_route, AudioFeedback::Applied);
        let texts = [success, fail, changed, bad].map(audio_feedback_text);
        assert_eq!(texts.iter().collect::<std::collections::BTreeSet<_>>().len(), 4);
    }

    #[test]
    fn w28_audio_dock_save_is_bound_to_original_revision_generation_connector_and_preference() {
        let origin = dock(9, 71, Some("DP-1"));
        let next = audio_dock_save_candidate(&origin, &origin, "fixture-output").unwrap();
        assert_eq!(next.active_plan().audio_sink, "fixture-output");
        assert_eq!(next.active_plan().connector_id, "DP-1");
        assert_eq!(next.active_plan().display_mode, origin.profile.active_plan().display_mode);
        assert_eq!(next.active_plan().scaling, origin.profile.active_plan().scaling);
        assert_ne!(origin.profile.active_plan().audio_sink, "fixture-output");
        for changed in [dock(10, 71, Some("DP-1")), dock(9, 72, Some("DP-1")),
            dock(9, 71, Some("HDMI-A-1")), dock(9, 0, None)] {
            assert!(audio_dock_save_candidate(&origin, &changed, "fixture-output").is_none());
        }
        let mut independent = origin.clone();
        independent.profile.set_preferred_audio_sink("other-output");
        assert!(audio_dock_save_candidate(&origin, &independent, "fixture-output").is_none());
        let handheld = dock(9, 0, None);
        assert_eq!(audio_dock_save_candidate(&handheld, &handheld, "fixture-headphone").unwrap()
            .active_plan().audio_sink, "fixture-headphone");
        assert!(audio_dock_save_candidate(&origin, &origin, "").is_none());
    }

    #[test]
    fn w52_settings_audio_departure_retires_before_next_paint_and_inner_visit_survives() {
        use std::sync::atomic::Ordering;
        let mut bp=BigPicture::default();
        bp.open(Page::Settings,1.0);
        assert_eq!(bp.page(),Page::Settings);
        bp.settings.section=AUDIO;
        let t=Instant::now();
        let key=visit(bp.page_focus_epoch);
        bp.settings.audio_readback.observe_visit(key,10,t);
        let ticket=bp.settings.audio_readback.issue_with_output_generation(t,Some(7)).unwrap();
        let live=bp.settings.audio_readback.visit.as_ref().unwrap().live.clone();
        // Returning from an internal device picker stays in this exact page.
        bp.settings.audio_readback.observe_visit(key,11,t+Duration::from_millis(30));
        assert!(live.load(Ordering::Acquire));
        assert_eq!(bp.settings.audio_readback.expected,Some(ticket));
        // Real page transition executes arrive synchronously, without
        // drawing any subsequent Settings frame.
        bp.open(Page::Tab(crate::bigpicture::Tab::Home),2.0);
        assert_ne!(bp.page(),Page::Settings);
        assert!(!live.load(Ordering::Acquire));
        assert!(bp.settings.audio_readback.expected.is_none());
        let mut late=packet(ticket,t+Duration::from_millis(40),server(5),false);
        late.edit=Some(AudioEditOutcome::Confirmed{preferred_sink:None,dock:None});
        assert!(bp.settings.audio_readback.accept(t+Duration::from_millis(41),late).is_none());
        assert!(bp.settings.audio_readback.fresh(t+Duration::from_millis(41)).is_none());
    }

    #[test]
    fn w52_settings_audio_graph_first_waits_for_managed_pair_and_rejoins_new_generation() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut r = SettingsAudioReadback::default();
        r.observe_visit(visit(1), 1, t);
        assert!(r.needs_coherent_probe(t, true, true), "first graph may run in parallel");
        let old = r.issue_with_output_generation(t, Some(0)).unwrap();
        r.accept(at(10), packet(old, at(10), server(1), false));
        assert!(!r.needs_coherent_probe(at(2_100), true, true), "managed read is still in flight");
        assert!(!settings_audio_generation_matches(Some(old), Some(0), Some(1)));
        assert!(!settings_audio_generation_matches(Some(old), Some(1), Some(1)));
        assert!(!settings_audio_generation_matches(Some(old), Some(0), None));
        assert!(r.needs_coherent_probe(at(2_200), false, true));
        let current = r.issue_with_output_generation(at(2_200), Some(1)).unwrap();
        assert_ne!(old, current);
        let svc = server(1);
        let mut fresh = packet(current, at(2_201), svc, false);
        let output = SettingsAudioNode { target: target(svc, SettingsAudioKind::Output, 50, "speaker"),
            label: "speaker".into(), volume: Some(41), mute: Some(false), is_default: true,
            active_profile: None, profiles: vec![] };
        let input = SettingsAudioNode { target: target(svc, SettingsAudioKind::Input, 60, "mic"),
            label: "mic".into(), volume: Some(45), mute: Some(false), is_default: true,
            active_profile: None, profiles: vec![] };
        fresh.graph.as_mut().unwrap().verified.nodes = vec![output.clone(), input.clone()];
        r.accept(at(2_201), fresh);
        assert!(r.accept(at(2_202), packet(old, at(2_202), svc, false)).is_none());
        let ticket = r.fresh(at(2_202)).map(|s| s.ticket);
        let joined = settings_audio_generation_matches(ticket, Some(1), Some(1));
        assert!(joined);
        let missing = SettingsMixerReadback { can_adjust: true, target_known: false,
            level_known: true, mute_known: true };
        assert_eq!(missing.reason_while_pending(Some(&output), true), t!("Checking audio devices…"));
        assert_eq!(missing.reason_while_pending(Some(&input), false), missing.unavailable_reason(Some(&input)));
        assert!(!missing.managed_ready());
        let joined_mixer = SettingsMixerReadback { target_known: joined, ..missing };
        assert!(joined_mixer.managed_ready());
        assert!(settings_master_volume_available(joined_mixer.managed_ready(), Some(41), Some(&output)));
        assert!(joined_mixer.reason_while_pending(Some(&input), false).is_empty());
        assert!(!r.needs_coherent_probe(at(2_202), false, false));
        assert!(!settings_audio_generation_matches(ticket, Some(1), Some(2)));
        assert!(!r.needs_coherent_probe(at(8_201), true, true));
        assert!(r.fresh(at(8_201)).is_none(), "six-second expiry is not renewed by waiting");
        r.retire();
        assert!(!r.needs_coherent_probe(at(8_202), false, true));
        assert!(r.accept(at(8_203), packet(current, at(8_203), svc, false)).is_none());
    }

    #[test]
    fn w52_settings_output_mismatch_recheck_is_bounded_and_never_replays_old_ticket() {
        let mut r=SettingsAudioReadback::default();
        let now=Instant::now();
        r.observe_visit(visit(1),1,now);
        let ticket=r.issue_with_output_generation(now,Some(7)).unwrap();
        r.accept(now,packet(ticket,now,server(5),false));
        r.recheck_output(now);
        assert!(r.needs_probe(now));
        let next=r.issue_with_output_generation(now,Some(8)).unwrap();
        let later=now+Duration::from_millis(20);
        r.accept(later,packet(next,later,server(5),false));
        r.recheck_output(later);
        assert!(!r.needs_probe(later),"same mismatch cannot repaint-loop");
        assert_eq!(r.fresh(later).unwrap().ticket,next);
        assert!(r.accept(later,packet(ticket,later,server(5),false)).is_none());
        assert_eq!(r.fresh(later).unwrap().ticket.output_generation,Some(8));
        r.recheck_output(now+AUDIO_REFRESH);
        assert!(r.needs_probe(now+AUDIO_REFRESH));
    }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    #[test]
    fn w52_settings_output_prewrite_lease_checks_exact_port_without_undoing_issued_receipt() {
        use std::sync::atomic::{AtomicBool,Ordering};
        let server=server(5);
        let target=target(server,SettingsAudioKind::Output,5,"fixture");
        let epoch=super::super::super::system::Controls::settings_output_epoch();
        let lease=std::sync::Arc::new(AtomicBool::new(true));
        let guard=SettingsOutputWriteGuard{epoch,lease:lease.clone(),current:target.clone(),
            current_port:Some("speaker".into()),requested:target.clone(),requested_port:Some("speaker".into())};
        let mut graph=AudioGraph{verified:SettingsAudioSnapshot{server,nodes:vec![SettingsAudioNode{
            target:target.clone(),label:"Fixture".into(),volume:Some(41),mute:Some(false),is_default:true,
            active_profile:None,profiles:vec![]}],captures_idle:None,policy:None},
            routes:AudioRouteIdentity{server,names:[Some(target.name.clone()),None],defaults:[Some(target.clone()),None]},
            output_ports:vec![(target.clone(),Some("speaker".into()))],output_epoch:Some(epoch),bt_cards:vec![]};
        let raw=r#"[{"index":11,"name":"fixture","properties":{"object.serial":"5"},"active_port":"speaker"}]"#;
        assert!(guard.matches_graph(&graph) && guard.matches_raw(raw));
        graph.output_ports[0].1=Some("headphones".into());
        assert!(!guard.matches_graph(&graph));
        assert!(!guard.matches_raw(&raw.replace("speaker","headphones")));
        graph.output_ports[0].1=Some("speaker".into());
        lease.store(false,Ordering::Release);
        assert!(!guard.matches_graph(&graph) && !guard.matches_raw(raw),"old lease cannot start command");
        assert!(guard.matches_requested(&graph),"already issued receipt still uses actual exact readback");
    }

    #[test]
    fn w28_audio_same_numeric_account_relogin_retires_old_completion() {
        let t = Instant::now();
        let mut readback = SettingsAudioReadback::default();
        let old_key = visit(5);
        readback.observe_visit(old_key, 10, t);
        let ticket = readback.issue(t).unwrap();
        let lease = readback.visit.as_ref().unwrap().live.clone();
        let current = t + Duration::from_millis(100);
        readback.observe_visit(AudioVisitKey { login: old_key.login + 1, ..old_key }, 11, current);
        assert!(!lease.load(std::sync::atomic::Ordering::Acquire));
        let mut completed = packet(ticket, current, server(5), false);
        completed.edit = Some(AudioEditOutcome::Confirmed { preferred_sink: Some("old".into()), dock: Some(dock(2, 0, None)) });
        assert!(readback.accept(current, completed).is_none());
        assert!(readback.fresh(current).is_none());
    }

    fn server(cookie: u32) -> SettingsAudioServer {
        SettingsAudioServer { cookie, socket_device: 5, socket_inode: 7 }
    }

    fn target(server: SettingsAudioServer, kind: SettingsAudioKind, serial: u64, name: &str) -> SettingsAudioTarget {
        SettingsAudioTarget { server, kind, index: 11, serial, name: name.into() }
    }

    fn packet(ticket: AudioTicket, observed_at: Instant, svc: SettingsAudioServer, with_bluetooth: bool) -> AudioProbeSnapshot {
        let bt_cards = if with_bluetooth { vec![audio_mixer::BluetoothAudioCardInfo {
            card_name: "bluez_card.fixture".into(), device_name: "Fixture".into(),
            active_profile: "a2dp-sink".into(), active_codec: audio_mixer::BluetoothAudioCodec::Sbc, profiles: vec![],
        }] } else { vec![] };
        AudioProbeSnapshot {
            ticket, observed_at, edit: None, invalidates: false,
            graph: Some(AudioGraph {
                routes: AudioRouteIdentity { server: svc, names: [None, None], defaults: [None, None] },
                output_ports:Vec::new(),output_epoch:None,
                verified: SettingsAudioSnapshot { server: svc, nodes: vec![], captures_idle: None, policy: None },
                bt_cards,
            }), game_ceiling: None }
    }

    #[test]
    fn w41_clear_readback_can_change_requested_route_but_never_other_direction() {
        let svc = server(5);
        let speaker = target(svc,SettingsAudioKind::Output,1,"speaker");
        let mic = target(svc,SettingsAudioKind::Input,2,"mic");
        let headphones = target(svc,SettingsAudioKind::Output,3,"headphones");
        let mut before = AudioRouteIdentity { server:svc,names:[Some(speaker.name.clone()),Some(mic.name.clone())],
            defaults:[Some(speaker.clone()),Some(mic.clone())] };
        let mut after = before.clone();
        after.names[0] = Some(headphones.name.clone());
        after.defaults[0] = Some(headphones);
        assert!(before.confirms_clear(&after,&speaker));
        after.defaults[1].as_mut().unwrap().serial += 1;
        assert!(!before.confirms_clear(&after,&speaker));
        after.defaults[1] = Some(mic.clone());
        after.names[1] = Some("different_mic".into());
        assert!(!before.confirms_clear(&after,&speaker));
        after.names[1] = Some(mic.name.clone());
        before.defaults[0] = None;
        assert!(!before.confirms_clear(&after,&speaker));
    }

    #[test]
    fn w19_audio_freshness_actual_observation_time_drives_refresh_and_expiry() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut state = SettingsAudioReadback::default();
        state.observe_visit(visit(1), 11, t);
        assert!(state.needs_probe(t));
        let req = state.issue(t).unwrap();
        state.accept(at(2_499), packet(req, at(500), server(1), true));
        assert!(!state.needs_probe(at(2_499)));
        assert!(state.needs_probe(at(2_500)));
        assert_eq!(state.fresh(at(6_499)).unwrap().graph.as_ref().unwrap().bt_cards.len(), 1);
        assert!(state.needs_probe(at(6_500)));
        assert!(state.fresh(at(6_500)).is_none());
        assert!(state.snapshot.is_none());
    }

    #[test]
    fn w19_audio_freshness_late_worker_does_not_restore_previous_visit() {
        let t = Instant::now();
        let mut state = SettingsAudioReadback::default();
        state.observe_visit(visit(1), 11, t);
        let req = state.issue(t).unwrap();
        let old_lease = state.visit.as_ref().unwrap().live.clone();
        // Same account, same page epoch and even adjacent frame numbers can
        // follow a hidden/suspended surface. The 90-second gap is not continuity.
        let reopened = t + Duration::from_secs(90);
        state.observe_visit(visit(1), 12, reopened);
        assert!(!old_lease.load(std::sync::atomic::Ordering::Acquire));
        assert_ne!(state.visit.as_ref().unwrap().id, req.visit);
        state.accept(reopened, packet(req, reopened, server(1), true));
        assert!(state.fresh(reopened).is_none());
        assert!(state.needs_probe(reopened));
        let new = state.issue(reopened).unwrap();
        state.accept(reopened, packet(new, reopened, server(2), false));
        assert!(state.fresh(reopened).is_some());
        // Leave the section, reselect it in the same frame; stale identity is gone.
        state.retire();
        state.observe_visit(visit(1), 12, reopened);
        assert!(state.fresh(reopened).is_none());
    }

    #[test]
    fn w19_audio_freshness_superseded_a_cannot_replace_b_or_replay_route_feedback() {
        let t = Instant::now();
        let mut state = SettingsAudioReadback::default();
        state.observe_visit(visit(1), 11, t);
        let a = state.issue(t).unwrap();
        let b = state.issue(t + Duration::from_millis(20)).unwrap();
        let now = t + Duration::from_millis(200);
        state.accept(now, packet(b, now, server(2), false));
        let later = now + Duration::from_millis(1);
        let mut stale = packet(a, later, server(1), true);
        stale.edit = Some(AudioEditOutcome::Confirmed { preferred_sink: Some("obsolete".into()), dock: None });
        assert!(state.accept(later, stale).is_none());
        assert!(state.accept(later, AudioProbeSnapshot {
            ticket: a, observed_at: later, graph: None, edit: Some(AudioEditOutcome::Unconfirmed), invalidates: true, game_ceiling: None }).is_none());
        let current = state.fresh(later).unwrap().graph.as_ref().unwrap();
        assert_eq!(current.routes.server, server(2));
        assert!(current.bt_cards.is_empty());
    }

    #[test]
    fn w19_audio_freshness_current_failure_and_expired_receipt_do_not_advance_age() {
        let t = Instant::now();
        let mut state = SettingsAudioReadback::default();
        state.observe_visit(visit(1), 11, t);
        let a = state.issue(t).unwrap();
        state.accept(t, packet(a, t, server(1), true));
        let later = t + Duration::from_secs(2);
        let b = state.issue(later).unwrap();
        state.accept(later, AudioProbeSnapshot { ticket: b, observed_at: later, graph: None, edit: None, invalidates: false, game_ceiling: None });
        assert_eq!(state.fresh(later).unwrap().observed_at, t);
        let expired = t + Duration::from_secs(6);
        assert!(state.needs_probe(expired));
        let backlogged = state.issue(expired).unwrap();
        let mut stale = packet(backlogged, expired, server(1), false);
        stale.edit = Some(AudioEditOutcome::Confirmed { preferred_sink: Some("obsolete".into()), dock: None });
        let arrival = expired + Duration::from_secs(6);
        assert!(state.accept(arrival, stale).is_none());
        assert!(state.fresh(arrival).is_none());
        assert!(state.needs_probe(arrival));
    }

    #[test]
    fn w53_settings_device_receipt_never_revives_after_observed_cutover() {
        use SettingsAudioKind::{Input, Output};
        let svc = server(1);
        let node = |kind, id, name: &str, selected| SettingsAudioNode {
            target: SettingsAudioTarget { server: svc, kind, index: id, serial: id as u64 + 100,
                name: name.into() },
            label: name.into(), volume: Some(50), mute: Some(false), is_default: selected,
            active_profile: None, profiles: vec![],
        };
        let base_nodes = vec![node(Output, 1, "out-a", true), node(Output, 2, "out-b", false),
            node(Input, 3, "mic-x", true), node(Input, 4, "mic-y", false)];
        let graph = |nodes| {
            let verified = SettingsAudioSnapshot { server: svc, nodes, captures_idle: Some(true), policy: None };
            let defaults = [Output, Input].map(|k| verified.current(k).map(|n| n.target.clone()));
            let names = defaults.each_ref().map(|d| d.as_ref().map(|n| n.name.clone()));
            AudioGraph { verified, routes: AudioRouteIdentity { server: svc, names, defaults },
                bt_cards: vec![], output_ports: vec![], output_epoch: None }
        };
        let origin = graph(base_nodes.clone());
        let selected = |a: usize, b: usize| {
            let mut nodes = base_nodes.clone();
            nodes[a].is_default = false;
            nodes[b].is_default = true;
            nodes
        };
        let b = selected(0, 1);
        let applied = graph(b.clone());
        let route = SettingsAudioRequest { target: b[1].target.clone(),
            edit: SettingsAudioEdit::Route { previous: Some(b[0].target.clone()) } };
        assert_eq!(route.command_if_fresh(&origin.verified).unwrap(), ["set-default-sink", "out-b"]);
        let mut interim = b.clone();
        interim[2].is_default = false;
        interim[3].is_default = true;
        let mut replaced = b.clone();
        replaced[2].target.serial += 80; // same native name and index, different object
        for cutover in [graph(interim), graph(replaced)] {
            let mut ticket = audio_mixer::SettingsDeviceReceiptFence::default();
            assert_eq!(origin.observe_device_receipt(&origin, &route, &mut ticket), Ok(false));
            assert_eq!(origin.observe_device_receipt(&cutover, &route, &mut ticket), Err(()));
            assert_eq!(origin.observe_device_receipt(&applied, &route, &mut ticket), Err(()));
        }
        // Only a new action gets a new fence. Stable old route can wait through
        // multiple samples; reaching the requested endpoint is still success.
        let mut fresh = audio_mixer::SettingsDeviceReceiptFence::default();
        for _ in 0..2 {
            assert_eq!(origin.observe_device_receipt(&origin, &route, &mut fresh), Ok(false));
        }
        assert_eq!(origin.observe_device_receipt(&applied, &route, &mut fresh), Ok(true));
        assert_eq!(origin.observe_device_receipt(&origin, &route, &mut fresh), Err(()));
        assert_eq!(origin.observe_device_receipt(&applied, &route, &mut fresh), Err(()));

        let x = &base_nodes[2].target;
        let mut replaced = base_nodes.clone();
        replaced[2].target.serial += 80;
        let mut missing = base_nodes.clone();
        missing.remove(2);
        let mut ambiguous = base_nodes.clone();
        ambiguous[3].is_default = true;
        let mut aliased = base_nodes.clone();
        let mut conflicting = aliased[2].clone();
        conflicting.is_default = false;
        conflicting.target.serial += 99; // no uniquely matched current object at this index
        aliased.push(conflicting);
        for edit in [SettingsAudioEdit::Gain { was: 50, to: 60, muted: false },
            SettingsAudioEdit::Mute { was: false, to: true }] {
            let mut done = base_nodes.clone();
            let argv = match &edit {
                SettingsAudioEdit::Gain { .. } => { done[2].volume = Some(60); ["set-source-volume", "3", "60%"] }
                _ => { done[2].mute = Some(true); ["set-source-mute", "3", "1"] }
            };
            let request = SettingsAudioRequest { target: x.clone(), edit };
            assert_eq!(request.command_if_fresh(&origin.verified).unwrap(), argv);
            let confirmed = graph(done);
            for cut in [selected(2, 3), replaced.clone(), missing.clone(), ambiguous.clone(),
                aliased.clone(), selected(0, 1)] {
                let mut ticket = audio_mixer::SettingsDeviceReceiptFence::default();
                assert_eq!(origin.observe_device_receipt(&origin, &request, &mut ticket), Ok(false));
                assert_eq!(origin.observe_device_receipt(&graph(cut), &request, &mut ticket), Err(()));
                assert_eq!(origin.observe_device_receipt(&confirmed, &request, &mut ticket), Err(()));
            }
            let mut fresh = audio_mixer::SettingsDeviceReceiptFence::default();
            assert_eq!(origin.observe_device_receipt(&origin, &request, &mut fresh), Ok(false));
            assert_eq!(origin.observe_device_receipt(&confirmed, &request, &mut fresh), Ok(true));
        }
    }

    #[test]
    fn w19_audio_freshness_same_name_replaced_endpoint_and_other_default_are_not_receipts() {
        let svc = server(1);
        let old_sink = target(svc, SettingsAudioKind::Output, 21, "speaker");
        let old_source = target(svc, SettingsAudioKind::Input, 22, "mic");
        let requested = target(svc, SettingsAudioKind::Output, 23, "headphones");
        let before = AudioRouteIdentity { server: svc, names: [Some("speaker".into()), Some("mic".into())],
            defaults: [Some(old_sink.clone()), Some(old_source.clone())] };
        let after = AudioRouteIdentity { server: svc, names: [Some("headphones".into()), Some("mic".into())],
            defaults: [Some(requested.clone()), Some(old_source)] };
        let request = SettingsAudioRequest { target: requested, edit: SettingsAudioEdit::Route { previous: Some(old_sink) } };
        assert!(before.confirms(&after, &request));
        let mut changed = after.clone();
        changed.defaults[0].as_mut().unwrap().serial += 1;
        assert!(!before.confirms(&changed, &request));
        changed = after.clone();
        changed.defaults[1].as_mut().unwrap().serial += 1;
        assert!(!before.confirms(&changed, &request));
        changed = after.clone();
        changed.server.cookie += 1;
        assert!(!before.confirms(&changed, &request));
    }

    #[test]
    fn w19_audio_freshness_bluetooth_metadata_requires_exact_card_from_one_packet() {
        let bytes = |serial| serde_json::json!([{
            "index": 11, "name": "bluez_card.fixture", "active_profile": "a2dp-sink-ldac",
            "properties": { "object.serial": serial, "device.api": "bluez5", "api.bluez5.codec": "ldac", "device.description": "Fixture" },
            "profiles": { "a2dp-sink-ldac": {"description": "High Fidelity", "available": "yes"},
                          "headset-head-unit": {"description": "Headset", "available": "no"} },
        }]).to_string();
        let raw = bytes(100);
        let nodes = audio_mixer::settings_audio_nodes(&raw, SettingsAudioKind::Card, server(1), None).unwrap();
        let cards = settings_audio_bluetooth_cards(&raw, &nodes);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].active_codec, audio_mixer::BluetoothAudioCodec::Ldac);
        assert_eq!(cards[0].profiles.len(), 1);
        assert!(settings_audio_bluetooth_cards(&bytes(101), &nodes).is_empty());
    }

    #[test]
    fn w19_audio_freshness_current_scope_change_withdraws_the_whole_graph() {
        let t = Instant::now();
        let mut state = SettingsAudioReadback::default();
        state.observe_visit(visit(1), 11, t);
        let a = state.issue(t).unwrap();
        state.accept(t, packet(a, t, server(1), true));
        let now = t + Duration::from_secs(2);
        let b = state.issue(now).unwrap();
        state.accept(now, AudioProbeSnapshot { ticket: b, observed_at: now, graph: None, edit: None, invalidates: true, game_ceiling: None });
        assert!(state.fresh(now).is_none());
        assert!(state.needs_probe(now));
    }
}

/// Rank a single pack by explicit system scope, then by verified presence.
/// Exact conventional names are a fallback only for drivers without scope.
#[cfg(any(test, target_os = "linux"))]
fn system_battery_rank(name: &str, uevent: &str) -> Option<(bool, bool)> {
    let (mut kind, mut scope, mut present, mut reported_name) = (None, None, None, None);
    for line in uevent.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let field = match key {
            "POWER_SUPPLY_TYPE" => &mut kind,
            "POWER_SUPPLY_SCOPE" => &mut scope,
            "POWER_SUPPLY_PRESENT" => &mut present,
            "POWER_SUPPLY_NAME" => &mut reported_name,
            _ => continue,
        };
        let value = value.trim();
        if field.is_some_and(|previous| previous != value) {
            return None;
        }
        *field = Some(value);
    }
    if !kind.is_some_and(|v| v.eq_ignore_ascii_case("Battery"))
        || name.is_empty()
        || reported_name.is_some_and(|v| v != name)
    {
        return None;
    }
    let system = match scope {
        Some(v) if v.eq_ignore_ascii_case("System") => true,
        Some(v) if v.eq_ignore_ascii_case("Unknown") => false,
        None => false,
        // Device-scoped, malformed or conflicting ownership is not a system pack.
        _ => return None,
    };
    let present = match present {
        Some("1") => true,
        None => false,
        _ => return None,
    };
    if !system {
        let name = name.to_ascii_lowercase();
        let conventional = matches!(
            name.as_str(),
            "battery" | "bms" | "main-battery" | "qcom-battery" | "qcom-battmgr-bat"
        ) || name
            .strip_prefix("bat")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
        if !conventional {
            return None;
        }
    }
    Some((system, present))
}

#[cfg(any(test, target_os = "linux"))]
fn select_system_battery<N: AsRef<str>, U: AsRef<str>>(
    rows: impl IntoIterator<Item = (N, U)>,
) -> Option<hardware_info::BatteryHealthTelemetry> {
    type Rank = (bool, bool);
    let mut best: Option<(Rank, N, hardware_info::BatteryHealthTelemetry)> = None;
    let mut ambiguous = false;
    for (name, raw) in rows {
        let Some(rank) = system_battery_rank(name.as_ref(), raw.as_ref()) else {
            continue;
        };
        if best.as_ref().is_some_and(|(old, _, _)| *old > rank) {
            continue;
        }
        let battery = hardware_info::parse_power_supply_uevent(raw.as_ref());
        if let Some((old, previous_name, previous_battery)) = &best
            && *old == rank
        {
            // Equal-priority distinct packs are ambiguous even when their
            // currently displayed values happen to be identical.
            ambiguous |= name.as_ref() != previous_name.as_ref() || battery != *previous_battery;
        } else {
            best = Some((rank, name, battery));
            ambiguous = false;
        }
    }
    if ambiguous {
        None
    } else {
        best.map(|(_, _, battery)| battery)
    }
}

#[cfg(test)]
mod system_battery_source_tests {
    use super::*;

    fn uevent(name: &str, metadata: &str, cycles: u32) -> String {
        format!("POWER_SUPPLY_NAME={name}\nPOWER_SUPPLY_TYPE=Battery\n{metadata}\nPOWER_SUPPLY_CYCLE_COUNT={cycles}\n")
    }

    #[test]
    fn w52_power_system_source_prefers_a_real_system_pack_in_both_orders() {
        let controller = uevent("battery", "POWER_SUPPLY_SCOPE=Device\nPOWER_SUPPLY_PRESENT=1", 99);
        let unplugged = uevent("BAT0", "POWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=0", 84);
        let fallback = uevent("BAT1", "POWER_SUPPLY_PRESENT=1", 31);
        let system = uevent("internal-pack", "POWER_SUPPLY_SCOPE=System", 12);
        let rows = [
            ("battery", controller.as_str()),
            ("BAT0", unplugged.as_str()),
            ("BAT1", fallback.as_str()),
            ("internal-pack", system.as_str()),
        ];
        for selected in [select_system_battery(rows), select_system_battery(rows.into_iter().rev())] {
            assert_eq!(selected.unwrap().cycle_count, Some(12));
        }
    }

    #[test]
    fn w52_power_system_source_rejects_absent_peripheral_and_partial_metadata() {
        let rows = [
            ("AC", "POWER_SUPPLY_TYPE=Mains\nPOWER_SUPPLY_ONLINE=1\n"),
            ("BAT0", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=Device\n"),
            ("BAT1", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_PRESENT=0\n"),
            ("BAT2", "POWER_SUPPLY_TYPE=BatteryFault\nPOWER_SUPPLY_SCOPE=System\n"),
            ("BAT3", "OTHER_POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\n"),
            ("BAT4", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=SystemFault\n"),
            ("BAT5", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_PRESENT=10\n"),
            ("BAT6", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_NAME=BAT6-extra\n"),
            ("BAT7", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_PRESENT=0\nPOWER_SUPPLY_PRESENT=1\n"),
            ("BAT8", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_SCOPE=Device\n"),
            ("BAT0-extra", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=Unknown\n"),
            ("wireless-headset", "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_PRESENT=1\n"),
        ];
        assert!(select_system_battery(std::iter::empty::<(&str, &str)>()).is_none());
        for row in rows {
            assert!(select_system_battery([row]).is_none(), "{}", row.0);
        }
        assert!(select_system_battery(rows).is_none());
    }

    #[test]
    fn w52_power_system_source_equal_priority_pack_conflict_is_unknown() {
        let a = uevent("BAT0", "POWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=1", 20);
        let b = uevent("BAT1", "POWER_SUPPLY_PRESENT=1\nPOWER_SUPPLY_SCOPE=System", 20);
        let conflicting = uevent("BAT0", "POWER_SUPPLY_PRESENT=1\nPOWER_SUPPLY_SCOPE=System", 21);
        for other in [("BAT1", b.as_str()), ("BAT0", conflicting.as_str())] {
            let rows = [("BAT0", a.as_str()), other];
            assert!(select_system_battery(rows).is_none());
            assert!(select_system_battery(rows.into_iter().rev()).is_none());
        }
        assert_eq!(
            select_system_battery([("BAT0", a.as_str()); 2]).unwrap().cycle_count,
            Some(20),
        );
    }

    #[test]
    fn w52_power_system_source_explicit_presence_breaks_fallback_conflicts() {
        let a = uevent("BAT0", "POWER_SUPPLY_SCOPE=Unknown", 20);
        let b = uevent("bms", "", 18);
        // Some drivers omit NAME or SCOPE. The exact enumerated basename
        // still has to be conventional; PRESENT=1 must match the whole value.
        let c = "POWER_SUPPLY_PRESENT=1\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_CYCLE_COUNT=0\n";
        let rows = [("BAT0", a.as_str()), ("bms", b.as_str()), ("battery", c)];
        for selected in [select_system_battery(rows), select_system_battery(rows.into_iter().rev())] {
            assert_eq!(selected.unwrap().cycle_count, Some(0));
        }
    }
}

fn receive_hardware_probe(settings: &mut SettingsState, now: Instant, wake: u64) {
    if let Some(rx) = &settings.hw_rx {
        match rx.try_recv() {
            Ok(snap) => {
                // Receipt time throttles the shared worker only. It is never
                // evidence of when the battery was actually sampled.
                // Retire the worker even when its wake is stale, so the same
                // poll can schedule the current wake without publishing old facts.
                if snap.wake == wake {
                    settings.hw_probe = Some((now, snap));
                }
                settings.hw_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => settings.hw_rx = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}

pub(super) fn poll_hardware_probe(
    settings: &mut SettingsState,
    f: &Frame,
    ctx: &egui::Context,
) -> (u64, Instant) {
    let now = Instant::now();
    let wake = current_wake_epoch();
    receive_hardware_probe(settings, now, wake);
    let next = settings.hw_probe.as_ref().and_then(|(received, snap)| {
        (snap.wake == wake).then_some(*received + Duration::from_secs(15))
    });
    if settings.hw_rx.is_none() {
        if let Some(next) = next.filter(|next| *next > now) {
            ctx.request_repaint_after(next - now);
        } else {
            settings.hw_rx = Some(start_hardware_probe(f, ctx.clone(), wake));
        }
    }
    if let Some((sampled_at, _)) = settings
        .hw_probe
        .as_ref()
        .and_then(|(_, snap)| snap.battery_health_at(wake, now))
    {
        ctx.request_repaint_after(
            (sampled_at + super::power::BATTERY_HEALTH_MAX_AGE).saturating_duration_since(now),
        );
    }
    (wake, now)
}

#[cfg(test)]
#[test]
fn w53_system_wake_retires_stale_workers_and_keeps_independent_build() {
    fn sample(wake: u64, release: &str) -> HardwareProbeSnapshot {
        let mut snap = HardwareProbeSnapshot { wake, ..Default::default() };
        snap.system.os_name = "Armada".into();
        snap.system.os_version = release.into();
        snap.system.kernel_release = format!("kernel-{release}");
        snap
    }
    fn queue(settings: &mut SettingsState) -> std::sync::mpsc::Sender<HardwareProbeSnapshot> {
        let (tx, rx) = std::sync::mpsc::channel();
        settings.hw_rx = Some(rx);
        tx
    }
    let now = Instant::now();
    let mut settings = SettingsState::default();
    settings.hw_probe = Some((now, sample(7, "old")));
    let lang = i18n::Lang::English;
    let values = |settings: &SettingsState, installed| {
        steam_system_identity_rows(
            settings.hw_probe.as_ref().and_then(|(_, snap)| snap.system_snapshot_at(8)),
            installed,
            lang,
        ).into_iter().map(|(_, value)| value).collect::<Vec<_>>()
    };
    let pending = queue(&mut settings);
    receive_hardware_probe(&mut settings, now, 8);
    assert!(settings.hw_rx.is_some());
    assert_eq!(values(&settings, Some("independent build")), ["independent build", "Unknown", "Unknown"]);
    pending.send(sample(7, "late")).unwrap();
    receive_hardware_probe(&mut settings, now, 8);
    assert!(settings.hw_rx.is_none());
    assert_eq!(settings.hw_probe.as_ref().unwrap().1.system.os_version, "old");
    assert_eq!(values(&settings, None), ["Unknown", "Unknown", "Unknown"]);
    drop(queue(&mut settings));
    receive_hardware_probe(&mut settings, now, 8);
    assert!(settings.hw_rx.is_none());
    assert_eq!(values(&settings, None), ["Unknown", "Unknown", "Unknown"]);
    queue(&mut settings).send(sample(8, "fresh")).unwrap();
    receive_hardware_probe(&mut settings, now, 8);
    assert_eq!(values(&settings, None), ["Armada fresh", "kernel-fresh", "Unknown"]);
    queue(&mut settings).send(sample(7, "late again")).unwrap();
    receive_hardware_probe(&mut settings, now, 8);
    assert_eq!(values(&settings, None), ["Armada fresh", "kernel-fresh", "Unknown"]);
    queue(&mut settings).send(HardwareProbeSnapshot { wake: 8, ..Default::default() }).unwrap();
    receive_hardware_probe(&mut settings, now, 8);
    assert_eq!(values(&settings, Some("independent build")), ["independent build", "Unknown", "Unknown"]);
}


#[cfg(test)]
#[test]
fn m45n_device_facts_keep_distinct_public_rows_on_missing_or_invalid_samples() {
    let lang = i18n::Lang::English;
    let [cpu, ram] = steam_device_sample_labels(lang);
    let project = |clock, total| steam_device_sample_rows(lang, clock, total).map(|row| {
        let Row::Info { label, value } = row else { panic!("Device facts are read-only") };
        (Id::unique(("bp-status", SYSTEM, label.as_str())), value)
    });
    let fresh = project(Some((300_001_000, 3_456_789_000)), Some(16_384));
    assert_eq!(fresh[0], (Id::unique(("bp-status", SYSTEM, cpu)), "300.001–3456.789 MHz".into()));
    assert_eq!(fresh[1], (Id::unique(("bp-status", SYSTEM, ram)), "16384 MiB".into()));
    assert_ne!(fresh[0].0, fresh[1].0);
    let missing = project(None, None);
    assert_eq!(missing[0], (fresh[0].0, "Unknown".into()));
    assert_eq!(missing[1], (fresh[1].0, "Unknown".into()));
    assert_eq!(project(Some((3_000_000, 2_000_000)), Some(16_384))[0], missing[0]);
    assert_eq!(project(Some((3_000_000, 2_000_000)), Some(16_384))[1], fresh[1]);
}

#[cfg(test)]
#[test]
fn m45n_classic_npu_display_retires_old_wake_even_while_worker_waits_or_fails() {
    let now = Instant::now();
    let locale = hardware_info::DisplayLocale::current();
    let mut state = SettingsState::default();
    let sample = |wake, preset| {
        let mut snap = HardwareProbeSnapshot { wake, ..Default::default() };
        snap.npu = hardware_info::ReadOnlyNpuSummary::new(true, preset, Some(51.0), None, None);
        snap
    };
    let project = |state: &SettingsState, wake| {
        let Row::Info { label, value } = classic_npu_row(
            state.hw_probe.as_ref().map(|(_, hw)| hw), wake, locale,
        ) else { panic!("NPU summary must remain read-only") };
        (Id::unique(("bp-status", SYSTEM, label.as_str())), value)
    };
    state.hw_probe = Some((now, sample(3, "old fixture")));
    let old = project(&state, 3);
    assert!(old.1.contains("old fixture"));
    let (tx, rx) = std::sync::mpsc::channel();
    state.hw_rx = Some(rx);
    receive_hardware_probe(&mut state, now, 4);
    let blank = (old.0, t!("Unknown").to_owned());
    assert_eq!(project(&state, 4), blank);
    drop(tx);
    receive_hardware_probe(&mut state, now, 4);
    assert_eq!(project(&state, 4), blank);
    for (wake, preset) in [(4, "new fixture"), (3, "late fixture")] {
        let (tx, rx) = std::sync::mpsc::channel();
        state.hw_rx = Some(rx);
        tx.send(sample(wake, preset)).unwrap();
        receive_hardware_probe(&mut state, now, 4);
        let current = project(&state, 4);
        assert_eq!(current.0, old.0);
        assert!(current.1.contains("new fixture") && !current.1.contains("old fixture"));
    }
}

#[cfg(test)]
#[test]
fn w53_system_mesa_driver_renders_only_current_driver_evidence() {
    let mut snap = HardwareProbeSnapshot { wake: 8, ..Default::default() };
    snap.system.os_name = "Armada".into();
    snap.system.kernel_release = "6.12".into();
    let lang = i18n::Lang::English;
    let mesa = |snap: Option<&HardwareProbeSnapshot>, lang| {
        let [_, _, (_, value)]: [_; 3] = steam_system_identity_rows(snap, None, lang)
            .try_into().expect("exactly three base device rows without boot readback");
        value
    };
    // Stock readback without a runtime witness never yields an invented
    // driver, even when other current OS/hardware facts are available.
    for lang in i18n::Lang::ALL {
        assert_eq!(mesa(snap.system_snapshot_at(8), lang), t!("Unknown", @lang lang));
    }
    snap.system.mesa_driver = "Verified driver fixture 24.3".into();
    assert_eq!(mesa(snap.system_snapshot_at(8), lang), "Verified driver fixture 24.3");
    assert_eq!(mesa(snap.system_snapshot_at(9), lang), "Unknown");
    snap.system.mesa_driver = "  ".into();
    assert_eq!(mesa(snap.system_snapshot_at(8), lang), "Unknown");
}

#[cfg(test)]
#[test]
fn w53_power_health_delayed_probe_and_resume_never_restart_original_ttl() {
    let sampled_at = Instant::now();
    let value = hardware_info::BatteryHealthTelemetry {
        temperature_deci_c: Some(370),
        power_now_uw: Some(8_000_000),
        status: hardware_info::BatteryStatus::Charging,
        ..Default::default()
    };
    let sample = BatteryHealthSample { sampled_at, wake: 7, value };
    let mut settings = SettingsState::default();
    let (tx, rx) = std::sync::mpsc::channel();
    settings.hw_rx = Some(rx);
    // The battery read happened, but the downstream NPU worker has not sent.
    receive_hardware_probe(&mut settings, sampled_at + Duration::from_secs(20), 7);
    assert!(settings.hw_probe.is_none());
    tx.send(HardwareProbeSnapshot { battery: Some(sample), wake: 7, ..Default::default() }).unwrap();
    let last_fresh = sampled_at + Duration::from_millis(29_999);
    receive_hardware_probe(&mut settings, last_fresh, 7);
    let (received_at, shared) = settings.hw_probe.as_ref().unwrap();
    assert_eq!(*received_at, last_fresh);
    // Power and System read the same sample; entering the second section
    // cannot renew its age or revive a result from before a wake.
    assert_eq!(shared.battery_health_at(7, last_fresh), Some((sampled_at, value)));
    assert_eq!(shared.battery_health_at(7, sampled_at + Duration::from_secs(30)), None);
    assert_eq!(shared.battery_health_at(8, last_fresh), None);
    assert_eq!(shared.battery_health_at(7, sampled_at - Duration::from_millis(1)), None);
    let (tx, rx) = std::sync::mpsc::channel();
    settings.hw_rx = Some(rx);
    tx.send(HardwareProbeSnapshot { battery: Some(sample), wake: 7, ..Default::default() }).unwrap();
    let late = sampled_at + Duration::from_secs(45);
    receive_hardware_probe(&mut settings, late, 8);
    assert_eq!(settings.hw_probe.as_ref().unwrap().0, last_fresh);
    assert_eq!(settings.hw_probe.as_ref().unwrap().1.battery_health_at(7, late), None);
    assert_eq!(settings.hw_probe.as_ref().unwrap().1.battery_health_at(8, late), None);
    let (tx, rx) = std::sync::mpsc::channel();
    settings.hw_rx = Some(rx);
    tx.send(HardwareProbeSnapshot { wake: 8, ..Default::default() }).unwrap();
    receive_hardware_probe(&mut settings, late, 8);
    assert_eq!(settings.hw_probe.as_ref().unwrap().1.battery_health_at(8, late), None);
    let (tx, rx) = std::sync::mpsc::channel();
    settings.hw_rx = Some(rx);
    let fresh = late + Duration::from_secs(1);
    let next = BatteryHealthSample { sampled_at: fresh, wake: 8, ..sample };
    tx.send(HardwareProbeSnapshot { battery: Some(next), wake: 8, ..Default::default() }).unwrap();
    receive_hardware_probe(&mut settings, fresh, 8);
    assert_eq!(settings.hw_probe.as_ref().unwrap().1.battery_health_at(8, fresh), Some((fresh, value)));
}

/// Strictly read-only hardware/battery/NPU telemetry probe (NEVER writes to `/run/vela-npu/power/`).
fn start_hardware_probe(
    f: &Frame,
    ctx: egui::Context,
    wake: u64,
) -> std::sync::mpsc::Receiver<HardwareProbeSnapshot> {
    let (tx, rx) = std::sync::mpsc::channel();
    f.app._rt.spawn_blocking(move || {
        let mut snap = HardwareProbeSnapshot { wake, ..Default::default() };
        snap.system.aurora_build = env!("CARGO_PKG_VERSION").to_owned();
        snap.system.update_channel = option_env!("AURORA_UPDATE_CHANNEL")
            .and_then(hardware_info::UpdateChannel::parse)
            .unwrap_or(hardware_info::UpdateChannel::Unknown);
        #[cfg(target_os = "linux")]
        {
            if let Ok(os_rel) = std::fs::read_to_string("/etc/os-release") {
                snap.system.read_os_release_identity(&os_rel);
            }
            if let Ok(rel) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
                snap.system.kernel_release = rel.trim().to_owned();
            }
            snap.system.desktop_compositor = std::env::var("XDG_CURRENT_DESKTOP")
                .or_else(|_| std::env::var("WAYLAND_DISPLAY"))
                .unwrap_or_else(|_| "Sway".to_owned());
            // This worker has no current Vulkan driver receipt. GPU model
            // text and installed ICD manifests are inventory, not selection
            // evidence; leave the driver unknown without probing devices.
            if let Ok(out) = std::process::Command::new("FEXInterpreter")
                .arg("--version")
                .output()
                && out.status.success()
                && let Ok(raw) = String::from_utf8(out.stdout)
                && let Some(line) = raw.lines().map(str::trim).find(|l| !l.is_empty())
            {
                snap.system.fex_version = line.to_owned();
            }
            // Keep the snapshot language-neutral; format the default when the row is rendered.
            snap.system.proton_default = client::proton_override().unwrap_or_default();
            // Stamp before reading this independent battery inventory;
            // neither the following NPU probe nor the UI can renew it.
            let sampled_at = Instant::now();
            if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
                let samples = entries.filter_map(|entry| {
                    let entry = entry.ok()?;
                    let name = entry.file_name().into_string().ok()?;
                    let raw = std::fs::read_to_string(entry.path().join("uevent")).ok()?;
                    Some((name, raw))
                });
                snap.battery = select_system_battery(samples).map(|value| BatteryHealthSample {
                    sampled_at,
                    wake,
                    value,
                });
            }
            // Strictly read-only NPU telemetry inspection.
            let svc_state = std::process::Command::new("systemctl")
                .args(["is-active", hardware_info::ODIN3_NPU_SERVICE_NAME])
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .unwrap_or_default();
            let npu_dir = std::path::Path::new(hardware_info::ODIN3_NPU_RUNTIME_DIR);
            let preset = std::fs::read_to_string(npu_dir.join("preset"))
                .or_else(|_| std::fs::read_to_string(npu_dir.join("profile")))
                .unwrap_or_default();
            let hmx = std::fs::read_to_string(npu_dir.join("hmx_temp")).ok();
            let hvx = std::fs::read_to_string(npu_dir.join("hvx_temp")).ok();
            let ddr = std::fs::read_to_string(npu_dir.join("ddr_temp")).ok();
            snap.npu = hardware_info::ReadOnlyNpuSummary::parse_read_only(
                &svc_state,
                &preset,
                hmx.as_deref(),
                hvx.as_deref(),
                ddr.as_deref(),
            );
        }
        snap.charge_limit = armada_power::probe_system_charge_limit();
        debug_assert!(snap.npu.is_read_only());
        debug_assert!(!snap.npu.writable());
        let _ = tx.send(snap);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    rx
}

pub(super) fn probe_plain_http_date_utc(cfg: &clock_recovery::PlainHttpDateProbeConfig) -> Option<u64> {
    use std::io::{Read as _, Write as _};
    use std::net::{TcpStream, ToSocketAddrs as _};
    if !cfg.is_valid() {
        return None;
    }
    for url in &cfg.endpoints {
        let Some(rest) = url.strip_prefix("http://") else {
            continue;
        };
        let (host_port, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let addr_str = if host_port.contains(':') {
            host_port.to_owned()
        } else {
            format!("{host_port}:80")
        };
        let Ok(mut addrs) = addr_str.to_socket_addrs() else {
            continue;
        };
        let Some(addr) = addrs.next() else {
            continue;
        };
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, cfg.timeout) else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(cfg.timeout));
        let _ = stream.set_write_timeout(Some(cfg.timeout));
        let req = format!("HEAD {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
        if stream.write_all(req.as_bytes()).is_err() {
            continue;
        }
        let mut buf = [0u8; 2048];
        if let Ok(n) = stream.read(&mut buf)
            && n > 0
            && let Ok(text) = std::str::from_utf8(&buf[..n])
            && let Some(utc) = clock_recovery::parse_http_response_date_header(text)
        {
            return Some(utc);
        }
    }
    None
}

// Validate both properties together. Duplicate/ambiguous data never means synced.
#[cfg(any(test, target_os = "linux"))]
fn local_clock_properties(raw: &str) -> Option<(bool, String)> {
    let (mut synchronized, mut zone) = (None, None);
    for line in raw.lines() {
        if let Some(value) = line.strip_prefix("NTPSynchronized=") {
            if synchronized.is_some() { return None; }
            synchronized = Some(match value { "yes" => true, "no" => false, _ => return None });
        } else if let Some(value) = line.strip_prefix("Timezone=") {
            if zone.is_some() || value.len() > 255 || value.split('/').any(|s| s.is_empty() || matches!(s, "." | "..")
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))) { return None; }
            zone = Some(value.to_owned());
        }
    }
    let sync = synchronized?;
    let parsed = net_diag::parse_timedatectl_show(raw);
    if parsed.ntp_synchronized != Some(sync) { return None; }
    Some((sync, zone?))
}

pub(super) fn start_clock_diag_probe(
    f: &Frame,
    ctx: egui::Context,
    anchor_secs: Option<u64>,
    detailed: bool,
    await_shared: bool,
    before_step: Option<(u64, Instant)>,
    step_at: Option<Instant>,
) -> std::sync::mpsc::Receiver<ClockProbeReceipt> {
    let (tx, rx) = std::sync::mpsc::channel();
    f.app._rt.spawn_blocking(move || {
        // Only an explicit diagnostic consults HTTP/chronyc. On wake wait
        // off-thread for the shared worker before considering a local fallback.
        let mut shared: Option<clock_recovery::ClockReadbackWitness> = None;
        if !detailed && await_shared {
            for _ in 0..30 {
                let now = Instant::now();
                shared = unified_clock_witness().filter(|w| {
                    w.fresh_at(now)
                        && step_at.is_none_or(|s| w.sampled_at >= s)
                        && before_step.is_none_or(|(g, at)| {
                            w.sampled_at >= at && (w.generation != g || w.sampled_at > at)
                        })
                });
                if shared.is_some() { break; }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let mut sampled_at = shared.as_ref().map_or_else(Instant::now, |w| w.sampled_at);
        let mut readback = shared.map(|w| w.value);
        #[cfg(all(not(test), target_os = "linux"))]
        if readback.is_none() && (detailed || !await_shared || before_step.is_some() || step_at.is_some()) {
            // Cold entry / independently verifying an ambiguous wall-step.
            // For a regular wake, the shared worker is the sole host reader.
            let started = Instant::now();
            let probed = std::process::Command::new("/usr/bin/timeout")
                .args(["--kill-after=1s", "2s", "/usr/bin/timedatectl", "--no-pager", "show",
                    "--property=NTPSynchronized", "--property=Timezone"])
                .stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output()
                .ok().filter(|out| out.status.success())
                .and_then(|out| local_clock_properties(std::str::from_utf8(&out.stdout).ok()?));
            if Instant::now().checked_duration_since(started)
                .is_some_and(|age| age < clock_recovery::CLOCK_READBACK_READ_WINDOW)
            {
                sampled_at = started;
                readback = probed;
            }
        }
        let timedatectl = readback.as_ref().map(|(sync, _)| net_diag::TimedatectlInfo {
            ntp_synchronized: Some(*sync), ..Default::default()
        });
        #[cfg(all(not(test), target_os = "linux"))]
        let chrony = detailed.then(|| {
            let out = std::process::Command::new("/usr/bin/timeout")
                .args(["--kill-after=1s", "2s", "chronyc", "tracking"])
                .stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
            out.status.success().then(|| net_diag::parse_chronyc_tracking(std::str::from_utf8(&out.stdout).unwrap_or("")))
        }).flatten();
        #[cfg(any(test, not(target_os = "linux")))]
        let chrony: Option<net_diag::ChronyTrackingInfo> = None;
        let http_utc = (detailed && !cfg!(test)).then(|| probe_plain_http_date_utc(
            &clock_recovery::PlainHttpDateProbeConfig::default())).flatten();
        let now_unix = net_diag::current_unix_secs().unwrap_or(0);
        let status = if let Some(net_utc) = http_utc {
            clock_recovery::assess_http_date_skew(
                now_unix,
                net_utc,
                clock_recovery::DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
            )
        } else if let Some(anchor) = anchor_secs {
            clock_recovery::detect_cold_boot_epoch(
                now_unix,
                anchor,
                clock_recovery::DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
            )
        } else {
            clock_recovery::ClockRecoveryStatus::Synced
        };

        let _ = tx.send(ClockProbeReceipt {
            diagnostic: ClockDiagSnapshot { timedatectl, chrony, http_utc, status, checked_unix: now_unix },
            readback,
            sampled_at,
        });
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    rx
}

fn unified_clock_witness() -> Option<clock_recovery::ClockReadbackWitness> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { clock_recovery::wake_readback::cached_witness() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { None }
}

fn schedule_clock_diag(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, explicit: bool) {
    let now = Instant::now();
    if bp.settings.clock_rx.is_some() || !bp.settings.clock_readback.reserve(explicit, now) { return; }
    let source = &bp.settings.clock_readback;
    let await_shared = cfg!(all(not(test), target_os = "linux", target_arch = "aarch64"))
        && (source.epoch.unwrap_or(0) != 0 || source.generation > 1);
    bp.settings.clock_rx = Some(start_clock_diag_probe(f, ctx.clone(), bp.clock_anchor_utc, explicit,
        await_shared, source.before_step, source.step_at));
}

fn accept_clock_result(state: &mut SettingsState, result: Result<ClockProbeReceipt, std::sync::mpsc::TryRecvError>, now: Instant) {
    use std::sync::mpsc::TryRecvError;
    if matches!(result, Err(TryRecvError::Empty)) { return; }
    state.clock_rx = None;
    if state.clock_readback.finish(now) && let Ok(receipt) = result {
        let fresh = now.checked_duration_since(receipt.sampled_at)
            .is_some_and(|age| age < clock_recovery::CLOCK_READBACK_MAX_AGE)
            && state.clock_readback.step_at.is_none_or(|step_at| receipt.sampled_at >= step_at);
        if fresh {
            state.clock_readback.explicit_receipt_at = state.clock_readback.explicit.then_some(receipt.sampled_at);
            state.clock_readback.local = receipt.readback.map(|value| (receipt.sampled_at, value));
            state.clock_probe = Some((receipt.sampled_at, receipt.diagnostic));
        }
    }
}

fn observe_clock_readback(state: &mut SettingsState, epoch: u64, now: Instant, wall: Option<u64>,
    shared: Option<clock_recovery::ClockReadbackWitness>) {
    if state.clock_readback.observe(epoch, now, wall, shared) { state.clock_probe = None; }
}

fn poll_clock_diag(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
    if !matches!(bp.clock_recovery_status, clock_recovery::ClockRecoveryStatus::SyncInProgress) {
        bp.settings.clock_readback.sync_warning = None;
    }
    let now = Instant::now();
    observe_clock_readback(&mut bp.settings, current_wake_epoch(), now, net_diag::current_unix_secs(), unified_clock_witness());
    if let Some(result) = bp.settings.clock_rx.as_ref().map(|rx| rx.try_recv()) {
        accept_clock_result(&mut bp.settings, result, now);
    }
    schedule_clock_diag(bp, f, ctx, false);
}

fn ntp_readback_label(sync: Option<bool>) -> &'static str {
    match sync { Some(true) => t!("NTP synced"), Some(false) => t!("NTP unsynced"), None => t!("NTP unknown") }
}

pub(super) fn format_clock_diag_status(bp: &BigPicture) -> String {
    format_clock_diag_status_at(bp, current_wake_epoch(), Instant::now(), net_diag::current_unix_secs())
}

fn fresh_clock_probe(bp: &BigPicture, now: Instant) -> Option<&ClockDiagSnapshot> {
    bp.settings.clock_probe.as_ref().filter(|(at, _)| {
        now.checked_duration_since(*at)
            .is_some_and(|age| age < clock_recovery::CLOCK_READBACK_MAX_AGE)
    }).map(|(_, probe)| probe)
}

fn clock_diag_recovery_prefix(status: clock_recovery::ClockRecoveryStatus) -> Option<String> {
    match status {
        clock_recovery::ClockRecoveryStatus::SkewDetectedViaHttpDate { delta_secs, .. } =>
            Some(format!("{} ({delta_secs:+}s)", t!("Clock skew detected"))),
        clock_recovery::ClockRecoveryStatus::ColdBootEpochDetected { .. } =>
            Some(t!("Cold-boot epoch detected").into()),
        _ => None,
    }
}

fn prepare_clock_sync(bp: &mut BigPicture, epoch: u64, now: Instant, wall: Option<u64>) {
    let warning = fresh_clock_probe(bp, now)
        .filter(|_| bp.settings.clock_readback.fresh_at(epoch, now, wall))
        .map(|probe| probe.status)
        .filter(|status| clock_diag_recovery_prefix(*status).is_some())
        .unwrap_or(bp.clock_recovery_status);
    // Preserve the reason for this recovery separately; it is not a fresh
    // NTP readback and cannot claim success after starting the operation.
    bp.settings.clock_readback.sync_warning = Some(warning);
    bp.settings.clock_readback.explicit_receipt_at = None;
    bp.settings.clock_probe = None;
}

fn format_clock_probe(probe: &ClockDiagSnapshot, local: Option<&(bool, String)>) -> String {
    let ntp_synced = probe.timedatectl.as_ref().and_then(|t| t.ntp_synchronized);
    let waiting = net_diag::ClockSyncReport::evaluate(
        probe.timedatectl.as_ref(), probe.chrony.as_ref(), Some(probe.checked_unix),
    ).is_waiting_for_ntp();
    let mut text = clock_diag_recovery_prefix(probe.status)
        .map_or_else(String::new, |prefix| format!("{prefix} · "));
    text.push_str(ntp_readback_label(ntp_synced.map(|sync| sync && !waiting)));
    if let Some((_, zone)) = local {
        text.push_str(" · ");
        text.push_str(zone);
    }
    if probe.http_utc.is_some() { text.push_str(" · HTTP Date OK"); }
    if waiting { text.push_str(&format!(" · {}", t!("Waiting for NTP sync"))); }
    text
}

fn format_clock_diag_status_at(bp: &BigPicture, epoch: u64, now: Instant, now_unix: Option<u64>) -> String {
    use clock_recovery::ClockRecoveryStatus as Status;
    let readback = &bp.settings.clock_readback;
    let fresh = readback.fresh_at(epoch, now, now_unix);
    let fresh_probe = fresh.then(|| fresh_clock_probe(bp, now)).flatten();
    let progress = t!("Probing NTP and HTTP Date…");
    if bp.clock_recovery_status == Status::SyncInProgress {
        let warning = readback.sync_warning.and_then(clock_diag_recovery_prefix)
            .or_else(|| fresh_probe.and_then(|probe| clock_diag_recovery_prefix(probe.status)));
        return warning.map_or_else(|| progress.to_owned(), |prefix| format!("{prefix} · {progress}"));
    }
    if !fresh { return ntp_readback_label(None).to_owned(); }
    if bp.settings.clock_rx.is_some() && readback.explicit_pending() {
        return progress.to_owned();
    }
    if let Some(probe) = fresh_probe.filter(|_| readback.explicit_receipt_fresh(now)) {
        // A detailed manual receipt is authoritative for its own result. In
        // particular, a refused timedatectl read must not inherit an old NTP value.
        return format_clock_probe(probe, readback.local_fresh_at(now));
    }
    if let Some((sync, zone)) = readback.shared_fresh_at(now).or_else(|| readback.local_fresh_at(now)) {
        let ntp = ntp_readback_label(Some(*sync));
        return match fresh_probe.map(|probe| probe.status) {
            Some(Status::SkewDetectedViaHttpDate { delta_secs, .. }) =>
                format!("{} ({delta_secs:+}s) · {ntp} · {zone} · HTTP Date OK", t!("Clock skew detected")),
            Some(Status::ColdBootEpochDetected { .. }) =>
                format!("{} · {ntp} · {zone}", t!("Cold-boot epoch detected")),
            _ => format!("{ntp} · {zone}"),
        };
    }
    if bp.settings.clock_rx.is_some() && !readback.explicit {
        return format!("{} · {}", ntp_readback_label(None), t!("Checking…"));
    }
    if let Some(probe) = fresh_probe {
        return format_clock_probe(probe, None);
    }
    let clock_diag = clock_recovery::diagnose_clock(now_unix.unwrap_or(0), bp.clock_anchor_utc, None);
    let clock_plan = clock_diag.recovery_plan();
    if !clock_diag.is_healthy() {
        match clock_plan.message_en {
            clock_recovery::CLOCK_RECOVERY_MSG_EN => t!("System clock is out of sync (possible cold-boot RTC reset), causing HTTPS/Steam connectivity to fail; click Sync Network Time to recover."),
            other => i18n::tr(other),
        }.to_string()
    } else {
        // A plausible wall clock is not proof of NTP synchronization.
        ntp_readback_label(None).to_owned()
    }
}

pub(super) fn start_bluetooth_probe(
    f: &Frame,
    ctx: egui::Context,
) -> std::sync::mpsc::Receiver<BluetoothProbeSnapshot> {

    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(target_os = "linux")]
    f.app._rt.spawn(async move {
        let sampled_at = Some(Instant::now());
        let rfkill = read_rfkill().await;
        let adapter_name = bluez_manager::find_bluetooth_rfkill(&rfkill)
            .map_or(bluez_manager::DEFAULT_ADAPTER, |entry| entry.name.as_str());
        let observed = tokio::time::timeout(Duration::from_secs(4), async {
            let bus = zbus::Connection::system().await.map_err(|e| bluez_manager::native::native_failure(&e))?;
            bluez_manager::native::bound_snapshot(&bus, adapter_name).await
        }).await;
        let (mut adapter, devices, witnesses, scan_controller, available, failure) = match observed {
            Ok(Ok((adapter, devices, witnesses, controller))) => (adapter, devices, witnesses, controller, true, None),
            Ok(Err(reason)) => (Default::default(), vec![], vec![], None, false, Some(reason)),
            Err(_) => (Default::default(), vec![], vec![], None, false, Some(bluez_manager::BtNativeFailure::TimedOut)),
        };
        bluez_manager::apply_bluetooth_rfkill(&mut adapter, &rfkill);
        let _ = tx.send(BluetoothProbeSnapshot { adapter, devices, rfkill, available, sampled_at, witnesses, scan_controller, failure, ..Default::default() });
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    #[cfg(not(target_os = "linux"))]
    {
        let _ = f;
        let _ = tx.send(BluetoothProbeSnapshot { sampled_at: Some(Instant::now()), ..Default::default() });
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    rx
}

/// Start one private BlueZ discovery worker. Its statuses belong exclusively
/// to the page's handle; this must never publish into the shared BT job queue.
fn start_bluetooth_scan(
    f: &Frame,
    ctx: egui::Context,
    request: std::sync::Arc<bluez_manager::BluetoothDiscovery>,
    origin: bluez_manager::ScanOrigin,
) {
    use bluez_manager::DiscoveryOutcome;

    if f.app.demo {
        request.finish(DiscoveryOutcome::Unavailable);
        ctx.request_repaint();
        return;
    }

    #[cfg(target_os = "linux")]
    f.app._rt.spawn(async move {
        // Queue delay, rfkill and BlueZ setup share one request-time limit.
        // The visible discovery window is separate and starts on worker ACK.
        let result = bluez_manager::native::scan(&origin, read_rfkill(), &request,
            || ctx.request_repaint_of(egui::ViewportId::ROOT)).await;
        request.finish(result);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    #[cfg(not(target_os = "linux"))]
    {
        let _ = origin;
        request.finish(DiscoveryOutcome::Unavailable);
        ctx.request_repaint();
    }
}

/// Translate validated hci-only actions to native BlueZ; revalidate any numeric rfkill index before writing.
pub(super) fn spawn_safe_bt_cmds(
    f: &Frame,
    ctx: egui::Context,
    cmds: Vec<bluez_manager::ArgvCommand>,
    rfkill_entries: Vec<bluez_manager::RfkillEntry>,
) {
    spawn_bt_job(f, ctx, cmds, rfkill_entries, None, None, None);
}

#[cfg(target_os = "linux")]
enum BtJobError { Native(bluez_manager::BtNativeFailure), Legacy(String) }
#[cfg(target_os = "linux")]
impl From<bluez_manager::BtNativeFailure> for BtJobError { fn from(reason: bluez_manager::BtNativeFailure) -> Self { Self::Native(reason) } }
#[cfg(target_os = "linux")]
impl From<String> for BtJobError { fn from(reason: String) -> Self { Self::Legacy(reason) } }
#[cfg(target_os = "linux")]
impl From<&str> for BtJobError { fn from(reason: &str) -> Self { Self::Legacy(reason.into()) } }
#[cfg(target_os = "linux")]
impl BtJobError {
    fn message(self) -> String { match self { Self::Native(reason) => reason.to_string(), Self::Legacy(reason) => reason } }
}

fn spawn_bt_job(
    f: &Frame, ctx: egui::Context, cmds: Vec<bluez_manager::ArgvCommand>,
    rfkill_entries: Vec<bluez_manager::RfkillEntry>,
    pair: Option<std::sync::Arc<bluez_manager::BtPairSession>>,
    forget: Option<BtForgetDevice>,
    device: Option<(BtRowTicket, Duration, std::sync::Arc<BtDeviceAttempt>)>,
) {
    #[cfg(target_os = "linux")]
    f.app._rt.spawn(async move {
        let result = tokio::time::timeout(Duration::from_secs(45), async {
            let _writer = BT_JOB.try_lock().map_err(|_| t!("Another Bluetooth change is pending").to_string())?;
            let bus = zbus::Connection::system().await.map_err(|e| if device.is_some() {
                BtJobError::Native(bluez_manager::native::native_failure(&e))
            } else { BtJobError::Legacy(e.to_string()) })?;
            let name = bluez_manager::find_bluetooth_rfkill(&rfkill_entries)
                .map_or(bluez_manager::DEFAULT_ADAPTER, |entry| entry.name.as_str());
            // Destructive removal is never an ordinary argv action. Under the
            // shared writer lock, preserve the actual user-confirmed identity.
            if let Some(expected) = forget.as_ref() {
                let binding = &expected.row;
                let command = bluez_manager::build_remove_forget_cmd(&binding.target.mac).map_err(|e| e.to_string())?;
                let expires = binding.observed_at + BT_FORGET_TTL;
                if pair.is_some() || device.is_some() || cmds.len() != 1 || cmds.first() != Some(&command)
                    || binding.target.adapter != name || !binding.target.paired
                    || Instant::now() >= expires
                    || bt_controller(&read_rfkill().await) != Some(binding.controller.clone()) {
                    return Err("Bluetooth forget target changed or unavailable".into());
                }
                return bluez_manager::native::bound_forget(&bus, name, &binding.target, expires).await.map_err(BtJobError::from);
            }
            if cmds.iter().any(|cmd| cmd.args.first().is_some_and(|v| v == "remove")) {
                return Err("Bluetooth forget requires confirmation".into());
            }
            let mut target = if let Some((ticket, max_age, attempt)) = device.as_ref() {
                if attempt.ticket != *ticket || pair.is_some() != ticket.mode.needs_pair_session()
                    || ticket.target.adapter != name || !ticket.fresh(Instant::now(), *max_age)
                    || ticket.mode.commands(&ticket.target.mac).map_err(|e| e.to_string())? != cmds
                    || bt_controller(&read_rfkill().await) != Some(ticket.controller.clone()) {
                    return Err(bluez_manager::BtNativeFailure::TargetChanged.into());
                }
                // The true writer lock, original scoped ticket and exact
                // validated arguments now belong to this operation number.
                // Native bound methods still verify the actual daemon object.
                attempt.accepted(attempt.operation, ticket.mode);
                ctx.request_repaint_of(egui::ViewportId::ROOT);
                Some(ticket.target.clone())
            } else { None };
            if target.is_none() && cmds.iter().any(|cmd| cmd.args.first().is_some_and(|verb|
                matches!(verb.as_str(), "connect" | "disconnect" | "pair"))) {
                return Err("Bluetooth device action requires a current observation".into());
            }
            for cmd in cmds {
                bluez_manager::validate_safe_radio_command(&cmd, &rfkill_entries).map_err(|e| e.to_string())?;
                if cmd.program == "rfkill" {
                    let current = read_rfkill().await;
                    let same_controller = current.iter().any(|e| e.kind == bluez_manager::RfkillKind::Bluetooth
                        && e.name == name && !e.hard_blocked && cmd.args == ["unblock".to_owned(), e.index.to_string()]);
                    if !same_controller { return Err("Bluetooth rfkill target changed or is blocked".into()); }
                    host_output("rfkill", &cmd.args).await?;
                } else {
                    if let Some(expected) = target.as_ref() {
                        let (ticket, _, attempt) = device.as_ref().ok_or("Bluetooth device observation missing")?;
                        if bt_controller(&read_rfkill().await) != Some(ticket.controller.clone()) {
                            return Err(bluez_manager::BtNativeFailure::TargetChanged.into());
                        }
                        if cmd.args.first().is_some_and(|v| v == "pair") {
                            let session = pair.as_ref().ok_or("Bluetooth pairing requires a user session")?;
                            if cmd.args.get(1) != Some(&session.mac) { return Err(bluez_manager::BtNativeFailure::TargetChanged.into()); }
                            target = Some(bluez_manager::native::pair_device_with_agent(name, session.clone(), ctx.clone(), expected).await?);
                        } else {
                            if let Some(session) = pair.as_ref().filter(|s| !s.active()) {
                                return Err(session.failure().unwrap_or(bluez_manager::BtNativeFailure::Cancelled).into());
                            }
                            if pair.is_some() {
                                attempt.accepted(attempt.operation, BtRowAction::Connect);
                                ctx.request_repaint_of(egui::ViewportId::ROOT);
                            }
                            bluez_manager::native::bound_device_action(&bus, name, &cmd, expected, pair.as_deref()).await?;
                        }
                    } else {
                        bluez_manager::native::device_action(&bus, name, &cmd).await?;
                    }
                }
            }
            Ok::<(),BtJobError>(())
        }).await;
        // Capture typed terminal evidence before ordinary teardown can mark a
        // successful session cancelled. The original 45-second deadline stays.
        let outcome = match &result {
            Ok(Ok(())) => BtDeviceOutcome::Succeeded,
            Ok(Err(BtJobError::Native(reason))) => BtDeviceOutcome::from_failure(*reason),
            Ok(Err(BtJobError::Legacy(_))) => pair.as_ref().and_then(|s| s.failure())
                .map_or(BtDeviceOutcome::Failed, BtDeviceOutcome::from_failure),
            Err(_) => BtDeviceOutcome::TimedOut,
        };
        // Preserve the original pair teardown-before-receipt ordering so the
        // existing prompt return can park its exact source before refresh.
        if let Some(session) = pair.as_ref() { session.cancel(); }
        if let Some((_, _, attempt)) = device.as_ref() {
            attempt.finish(attempt.operation, Instant::now(), outcome);
        } else {
            let result = result.map_err(|_| t!("Bluetooth operation timed out").to_string()).and_then(|x| x.map_err(BtJobError::message));
            receipt(&BT_RECEIPTS, result.map(|_| t!("Bluetooth device state updated").to_string()));
        }
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    #[cfg(not(target_os = "linux"))]
    {
        if let Some(session) = pair { session.cancel(); }
        let _ = (f, cmds, rfkill_entries, forget);
        if let Some((_, _, attempt)) = device {
            attempt.finish(attempt.operation, Instant::now(), BtDeviceOutcome::Failed);
        } else {
            receipt(&BT_RECEIPTS, Err(t!("Bluetooth unavailable").into()));
        }
        ctx.request_repaint();
    }
}

fn restore_modal_origin(bp: &mut BigPicture, origin: Id) {
    bp.focus.redirect_direction(origin);
    bp.settings.last_focus = Some(origin);
    bp.preferred = Some(origin);
}

#[cfg(test)]
fn bt_origin(mac: &str) -> Id {
    Id::unique(("bp-set-row", BLUETOOTH, format!("bt-dev-{mac}").as_str()))
}

fn bt_pair_return_origin(bp: &BigPicture,
    session: &std::sync::Arc<bluez_manager::BtPairSession>, scope: Option<RadioSettingsVisit>,
    now: Instant) -> Id
{
    if session.target_retired() {
        return bt_forget_refresh_origin();
    }
    bp.settings.bt_pair_origin.as_ref()
        .filter(|origin| origin.owns_session(session) && origin.current_parent(bp)
            && scope.is_none_or(|current| current == origin.scope))
        .map_or_else(bt_forget_refresh_origin, |origin| origin.return_id(bp.settings.bt_cache.as_ref(), now))
}

fn restore_bt_pair_origin(bp: &mut BigPicture, id: Id) {
    // The next row can have a different action after pairing; the prompt
    // close/Back input cannot become its A/Enter gesture.
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = Some(id);
    restore_modal_origin(bp, id);
}

pub(super) fn cancel_pair_back(bp: &mut BigPicture) -> bool {
    if let Some(modal) = bp.settings.bt_forget_confirm.as_ref() {
        if modal.cancelled {
            // A duplicate Back before the next real ROOT paint cannot pop Settings.
            return true;
        }
        let id = modal.current_parent(bp).then(|| {
            if modal.device.row.matches(bp.settings.bt_cache.as_ref(), Instant::now(), BT_FORGET_TTL) {
                modal.origin
            } else { bt_forget_refresh_origin() }
        });
        if let Some(id) = id {
            // Context-free Back cannot publish the same-object focus park.
            // Keep only this cancelled review until the next real ROOT paint
            // invokes restore_closed_bt_forget before ordinary inventory refresh.
            if let Some(modal) = bp.settings.bt_forget_confirm.as_mut() {
                modal.cancelled = true;
            }
            bp.osk.reset_focus();
            restore_bt_pair_origin(bp, id);
        } else {
            bp.settings.bt_forget_confirm = None;
        }
        return true;
    }
    let Some(session) = bp.settings.bt_pair_session.as_ref() else { return false };
    let shown = bp.settings.bt_pair_modal.is_some() || bp.settings.bt_pair_origin.as_ref()
        .is_some_and(|origin| origin.owns_session(session) && origin.progress.is_some());
    let active = session.active() || shown;
    let origin = bt_pair_return_origin(bp, session, None, Instant::now());
    let owns_focus = shown || bp.settings.bt_pair_origin.as_ref().is_some_and(|bound|
        bound.owns_session(session) && bound.current_parent(bp)
            && bp.focus.current.is_some_and(|id| id == bound.ticket.id()
                || (origin != bt_forget_refresh_origin() && id == origin)));
    // An explicit Back may have cancelled a waiting, prompt-less session.
    // Its next real ROOT render owns the parked return and cleanup, not a
    // duplicate Back in the same batch.
    if !session.active() && owns_focus && session.failure() == Some(bluez_manager::BtNativeFailure::Cancelled) {
        return true;
    }
    let prompt = session.visible_prompt();
    if bp.settings.bt_pair_modal.as_ref().is_some_and(|modal|
        modal.review.editor_back_pending && prompt.as_ref().is_some_and(|p| p.id == modal.prompt.id))
    {
        return true; // The same Back edge cannot also dismiss the parent before the next draw.
    }
    if let Some(visible) = prompt.as_ref().filter(|p| p.kind.input())
        && bp.settings.bt_pair_modal.as_ref().is_some_and(|modal| modal.prompt.id == visible.id)
        && bp.settings.bt_pair_origin.as_ref().is_some_and(|bound| {
            bound.owns_session(session) && bound.current_parent(bp)
                && visible.mac.eq_ignore_ascii_case(&bound.ticket.target.mac)
        })
        && let Some(mut draft) = session.take_entry(visible.id)
    {
        let editing = std::mem::replace(&mut draft.editing, false);
        let returned = session.return_entry(visible.id, draft);
        if editing {
            if let Some(modal) = bp.settings.bt_pair_modal.as_mut() {
                modal.review.editor_back_pending = true;
                modal.review.geometry = None;
                modal.pointer_armed = false;
            }
            bp.osk.reset_focus();
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            if returned {
                bp.focus.redirect_direction(Id::unique(("bt-input-edit", visible.id)));
            }
            // On expiry/replacement, the render path resolves the new request.
            // This editor-owned edge is never replayed into the parent layer.
            return true;
        }
    }
    if let Some(prompt) = prompt {
        session.answer_cancelled(prompt.id);
    }
    // Context-free Back cannot publish the same-object focus park. Leave
    // only this cancelled exact session/origin to the next real root paint,
    // which uses restore_closed_bt_pair before ordinary inventory refresh.
    // No live prompt/permission survives cancellation.
    let deferred_origin = (active && owns_focus && !session.target_retired()).then(|| {
        bp.settings.bt_pair_origin.as_ref().filter(|bound| bound.owns_session(session)
            && bound.current_parent(bp)).map(|bound| bound.ticket.id())
    }).flatten();
    if let Some(old_row) = deferred_origin {
        session.cancel();
        bp.osk.reset_focus();
        // For a prompt-less wait and missing cache, keep the exact old
        // logical origin until the paint parks it on Refresh. Never guess
        // another device or consume the Back edge as a fresh A.
        let landing = if !shown && origin == bt_forget_refresh_origin() { old_row } else { origin };
        restore_bt_pair_origin(bp, landing);
        return true;
    }
    bp.settings.cancel_bt_pair();
    if active {
        bp.osk.reset_focus();
        if owns_focus {
            restore_bt_pair_origin(bp, origin);
        } else {
            // Back can cancel a waiting request even after the user has
            // scrolled to another row. Do not reopen its old focus or scroll.
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
    }
    active
}

fn pair_focus(fresh: bool, current: Option<Id>, cancel: Id, confirm: Option<Id>) -> Id {
    if fresh { return cancel; }
    confirm.filter(|id| current == Some(*id)).unwrap_or(cancel)
}

fn pair_choice(fresh: bool, cancel: bool, pair: bool, can_confirm: bool) -> Option<bluez_manager::BtPairDecision> {
    if fresh { None } else if cancel { Some(bluez_manager::BtPairDecision::Reject) }
    else if can_confirm && pair { Some(bluez_manager::BtPairDecision::Confirm) } else { None }
}

fn restore_closed_bt_pair(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    session: &std::sync::Arc<bluez_manager::BtPairSession>,
    scope: RadioSettingsVisit,
    shown: bool,
    now: Instant,
) -> bool {
    let Some(bound) = bp.settings.bt_pair_origin.as_ref().filter(|bound|
        bound.owns_session(session) && bound.current_parent(bp) && bound.scope == scope)
    else { return false; };
    let refresh = bt_forget_refresh_origin();
    let retired = session.target_retired();
    let known = if retired { refresh } else { bound.return_id(bp.settings.bt_cache.as_ref(), now) };
    if !shown && (bp.focus.last_dir.is_some()
        || !bp.focus.current.is_some_and(|id| id == bound.ticket.id() || (known != refresh && id == known)))
    {
        // The waiting stage need not cover the page with a prompt. If the
        // user has resumed navigating the list, a terminal result must not
        // steal control back to the pairing origin.
        return false;
    }

    // The scoped device terminal retires the pre-action cache. Hand the
    // already admitted origin to the existing focus-only parking path first.
    // Only a previously presented current row is eligible for immediate
    // focus; a fresh publication can independently restore the same object.
    let key = Id::unique(("bp-bt-presented-root", ctx.viewport_id()));
    let mut rows = ctx.data(|d| d.get_temp::<BtPublication>(key))
        .filter(|publication| publication.visit.scope == scope)
        .map(|publication| publication.visit.rows).unwrap_or_default();
    rows.retain(|row| matches!(row, BtPresentedRow::Device(ticket)
        if known != refresh && row.id() == known && bound.same_object(ticket)));
    let origin = if rows.len() == 1 { known } else { rows.clear(); refresh };
    // A display prompt can close before the operation ends. Keep its actual
    // session on this focus-only ticket so a later fallible event also revokes
    // any already-parked return to an identical replacement.
    let parked = (!retired).then(|| BtParkedFocus::Pair(
        BtPresentedRow::Device(bound.ticket.clone()), session.clone(),
    ));
    // Reading the frame number inside data_mut would re-enter the Context lock.
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(key, BtPublication {
        visit: BtPresentedVisit { scope, rows },
        frame,
        parked,
    }));
    bp.osk.reset_focus();
    restore_bt_pair_origin(bp, origin);
    true
}

#[derive(Clone, Copy, PartialEq)]
struct BtPairReviewGeometry {
    card: Rect,
    body: Rect,
    address: Rect,
    challenge: Option<Rect>,
    field: Option<Rect>,
    buttons: [Option<Rect>; 2],
    scale: (f32, f32),
}

#[derive(Default)]
struct BtPairReviewInput {
    geometry: Option<BtPairReviewGeometry>,
    transition_frame: Option<u64>,
    scroll_frame: Option<u64>,
    scroll: f32,
    editor_back_pending: bool,
    editor_back_frame: Option<u64>,
}

struct BtPairReviewLayout {
    geometry: BtPairReviewGeometry,
    body: Vec<std::sync::Arc<egui::Galley>>,
    address: std::sync::Arc<egui::Galley>,
    challenge: Option<std::sync::Arc<egui::Galley>>,
    labels: [Option<std::sync::Arc<egui::Galley>>; 2],
    gap: f32,
    height: f32,
}

fn bt_pair_wrap(p: &egui::Painter, text: &str, font: egui::FontId, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, Color32::PLACEHOLDER, width.max(1.0));
    job.halign = egui::Align::Center;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = None;
    p.layout_job(job)
}

// Keep the full address, code and action labels; fit the hinted glyphs to the
// real reserved band, not to an estimated average character width.
fn bt_pair_fit(p: &egui::Painter, text: &str, mut font: egui::FontId, limit: egui::Vec2,
    wrap: bool) -> std::sync::Arc<egui::Galley>
{
    let limit = limit.max(vec2(1.0, 1.0));
    let measure = |font: egui::FontId| if wrap {
        bt_pair_wrap(p, text, font, limit.x)
    } else {
        p.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER)
    };
    let mut galley = measure(font.clone());
    for _ in 0..8 {
        let size = galley.size();
        if size.x <= limit.x && size.y <= limit.y { return galley; }
        let ratio = (limit.x / size.x.max(1.0)).min(limit.y / size.y.max(1.0));
        let next = (font.size * ratio * 0.94).min(font.size - 0.25).max(1.0);
        if next >= font.size { return galley; }
        font.size = next;
        galley = measure(font.clone());
    }
    if (galley.size().x > limit.x || galley.size().y > limit.y) && font.size > 1.0 {
        font.size = 1.0;
        galley = measure(font);
    }
    galley
}

fn bt_pair_uncovered_review(bounds: Rect, keyboard: Option<Rect>) -> Rect {
    let Some(covered) = keyboard.map(|rect| rect.intersect(bounds)).filter(|rect| rect.is_positive()) else {
        return bounds;
    };
    let above = Rect::from_min_max(bounds.min, pos2(bounds.right(), covered.top()));
    let below = Rect::from_min_max(pos2(bounds.left(), covered.bottom()), bounds.max);
    if above.height() >= below.height() { above } else { below }
}

fn bt_pair_review_layout(p: &egui::Painter, bounds: Rect, s: f32, text_scale: f32, rows: &[(&str, f32)],
    address: &str, challenge: Option<&str>, entry: bool, labels: [Option<&str>; 2]) -> Option<BtPairReviewLayout>
{
    if !bounds.is_positive() || !bounds.is_finite() { return None; }
    let width = (580.0 * s).min(bounds.width());
    let h = bounds.height();
    let edge_x = (18.0 * s).min(width * 0.1);
    let edge_y = (15.0 * s).min(h * 0.04);
    let gap = (8.0 * s).min(width * 0.04).min(h * 0.022);
    let left = bounds.center().x - width * 0.5 + edge_x;
    let right = bounds.center().x + width * 0.5 - edge_x;
    let inner = right - left;
    let subtitle = w::font_semibold(18.0 * s * text_scale);
    let body: Vec<_> = rows.iter().filter(|(text, _)| !text.is_empty()).map(|(text, size)|
        bt_pair_wrap(p, text, w::font_semibold(size * s * text_scale), inner - 2.0 * gap))
        .collect();
    let height = body.iter().map(|g| g.size().y).sum::<f32>() + gap * body.len().saturating_sub(1) as f32;
    let button_count = labels.iter().flatten().count();
    let button_width = if button_count == 2 { (inner - gap) * 0.5 } else { inner };
    let label_height = labels.iter().flatten().map(|label|
        bt_pair_wrap(p, label, subtitle.clone(), button_width - 2.0 * gap).size().y)
        .fold(0.0_f32, f32::max);
    let button_h = if button_count == 0 { 0.0 } else {
        (46.0 * s).max(label_height + 2.0 * gap).min(h * 0.31)
    };
    let field_h = if entry { (45.0 * s).max(26.0 * s * text_scale).min(h * 0.22) } else { 0.0 };
    let code_h = if challenge.is_some() { (39.0 * s * text_scale).min(h * 0.22) } else { 0.0 };
    let address_h = (25.0 * s * text_scale).min(h * 0.16);
    let reserved = |band| if band > 0.0 { band + gap } else { 0.0 };
    let card_h = (310.0 * s).max(height + 2.0 * edge_y + reserved(button_h)
        + reserved(field_h) + reserved(code_h) + reserved(address_h)).min(h);
    let card = Rect::from_center_size(bounds.center(), vec2(width, card_h));
    let mut bottom = card.bottom() - edge_y;
    let mut band = |height: f32| {
        (height > 0.0).then(|| {
            let rect = Rect::from_min_max(pos2(left, bottom - height), pos2(right, bottom));
            bottom = rect.top() - gap;
            rect
        })
    };
    let footer = band(button_h);
    let field = band(field_h);
    let code = band(code_h);
    let address_box = band(address_h)?;
    let body_box = Rect::from_min_max(pos2(left, card.top() + edge_y), pos2(right, bottom));
    if !body_box.is_positive() { return None; }
    let buttons = std::array::from_fn(|i| labels[i].and(footer).map(|rect| {
        if button_count == 1 { rect } else {
            let x = rect.left() + i as f32 * (button_width + gap);
            Rect::from_min_max(pos2(x, rect.top()), pos2(x + button_width, rect.bottom()))
        }
    }));
    let address = bt_pair_fit(p, address, w::font(16.0 * s * text_scale), address_box.size(), false);
    let challenge = challenge.zip(code).map(|(text, rect)|
        bt_pair_fit(p, text, w::font_semibold(34.0 * s * text_scale), rect.size(), false));
    let labels = std::array::from_fn(|i| labels[i].zip(buttons[i]).map(|(text, rect)|
        bt_pair_fit(p, text, subtitle.clone(), rect.size() - vec2(2.0 * gap, gap), true)));
    Some(BtPairReviewLayout {
        geometry: BtPairReviewGeometry { card, body: body_box, address: address_box, challenge: code, field,
            buttons, scale: (s, text_scale) },
        body, address, challenge, labels, gap, height,
    })
}

fn bt_pair_centered(p: &egui::Painter, rect: Rect, galley: std::sync::Arc<egui::Galley>, fg: Color32) {
    // Do not add device names, addresses or comparison codes to QA label logs.
    let origin = rect.center() - galley.size() * 0.5 - galley.rect.min.to_vec2();
    p.with_clip_rect(rect).galley(origin, galley, fg);
}

fn bt_pair_review_frame(bp: &mut BigPicture, ctx: &egui::Context, modal: &mut BtPairModal,
    geometry: Option<BtPairReviewGeometry>) -> bool
{
    bt_pair_review_transition(bp, ctx, &mut modal.review, &mut modal.pointer_armed, modal.fresh, geometry)
}

fn bt_pair_review_transition(bp: &mut BigPicture, ctx: &egui::Context,
    review: &mut BtPairReviewInput, pointer_armed: &mut bool, fresh: bool,
    geometry: Option<BtPairReviewGeometry>) -> bool
{
    let frame = ctx.cumulative_frame_nr();
    if fresh || review.geometry != geometry {
        review.geometry = geometry;
        review.transition_frame = Some(frame);
        *pointer_armed = false;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    review.transition_frame == Some(frame)
}

fn bt_pair_paint_review(ui: &Ui, f: &Frame, review: &mut BtPairReviewInput, scroll_id: Id,
    layout: &BtPairReviewLayout, p: &egui::Painter, bg: Color32, fg: Color32)
{
    let g = layout.geometry;
    p.rect_filled(g.card, paint::radius(10.0 * f.s), bg);
    let viewport = p.with_clip_rect(g.body);
    let max = (layout.height - g.body.height()).max(0.0);
    let drag = ui.interact(g.body, scroll_id, egui::Sense::drag());
    let wheel = if ui.rect_contains_pointer(g.body) {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else { 0.0 };
    let frame = ui.ctx().cumulative_frame_nr();
    let delta = if review.scroll_frame == Some(frame) { 0.0 }
        else { f.stick_scroll - wheel - drag.drag_delta().y };
    review.scroll_frame = Some(frame);
    let position = review.scroll + if delta.is_finite() { delta } else { 0.0 };
    review.scroll = position.clamp(0.0, max);
    let mut y = g.body.top() - review.scroll;
    for text in &layout.body {
        let line = Rect::from_min_size(pos2(g.body.left() + layout.gap, y),
            vec2(g.body.width() - 2.0 * layout.gap, text.size().y));
        if line.intersects(g.body) {
            bt_pair_centered(&viewport, line, text.clone(), fg);
        }
        y = line.bottom() + layout.gap;
    }
    if max > 0.0 {
        let height = (g.body.height().powi(2) / layout.height).max(layout.gap).min(g.body.height());
        let top = g.body.top() + (g.body.height() - height) * review.scroll / max;
        let track = Rect::from_min_size(pos2(g.body.right() - (2.0 * f.s).min(layout.gap), top),
            vec2((2.0 * f.s).min(layout.gap), height));
        viewport.rect_filled(track, CornerRadius::ZERO, fg.gamma_multiply(0.45));
    }
    bt_pair_centered(p, g.address, layout.address.clone(), fg);
    if let Some((rect, galley)) = g.challenge.zip(layout.challenge.as_ref()) {
        bt_pair_centered(p, rect, galley.clone(), fg);
    }
}

fn bt_pair_paint_button(p: &egui::Painter, f: &Frame, rect: Rect, galley: std::sync::Arc<egui::Galley>,
    focused: bool, fg: Color32)
{
    p.rect_filled(rect, paint::radius(6.0 * f.s), if focused { f.t.accent } else { f.t.surface_hover });
    bt_pair_centered(p, rect, galley, if focused { f.t.on_accent } else { fg });
}

fn bt_pair_text_scale(bp: &BigPicture, ctx: &egui::Context) -> f32 {
    use crate::bigpicture::steam_ui::settings_paint::{settings_text_scale_pct, text_scale_factor};
    if bp.is_steam_skin() { text_scale_factor(settings_text_scale_pct(ctx)) } else { 1.0 }
}

fn bt_pair_escape(ui: &Ui) -> bool {
    ui.input(|i| i.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. })))
}

struct BtPairProgress {
    display: BtDeviceDisplay,
    last_frame: u64,
    review: BtPairReviewInput,
    pointer_armed: bool,
}

fn bt_pair_progress_status_for(lang: i18n::Lang, display: BtDeviceDisplay) -> &'static str {
    match display {
        BtDeviceDisplay::Requested => steam_system_text_for(lang,
            "Waiting to pair…", "Dans l’attente de l’appairage…", "Esperando el emparejamiento…",
            "Ожидание сопряжения…", "正在等待配对…"),
        BtDeviceDisplay::Accepted(BtRowAction::PairAndConnect) => steam_system_text_for(lang,
            "Pairing…", "Appairage…", "Emparejando…", "Сопряжение…", "正在配对…"),
        BtDeviceDisplay::Accepted(BtRowAction::Connect) => i18n::tr_for_language(lang, "Connecting…"),
        _ => display.label(),
    }
}

fn bt_pair_progress_layout_for(
    lang: i18n::Lang,
    p: &egui::Painter,
    bounds: Rect,
    s: f32,
    text_scale: f32,
    origin: Option<&BtPairOrigin>,
    mac: &str,
    display: BtDeviceDisplay,
) -> Option<BtPairReviewLayout> {
    let status = bt_pair_progress_status_for(lang, display);
    let name: String = origin
        .map(|bound| bound.pair_name.as_str())
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let cancel = i18n::tr_for_language(lang, "Cancel");
    bt_pair_review_layout(p, bounds, s, text_scale,
        &[(status, 23.0), (name.trim(), 19.0)], mac, None, false, [Some(cancel), None])
}

fn show_bt_pair_progress(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame,
    session: &std::sync::Arc<bluez_manager::BtPairSession>, scope: RadioSettingsVisit,
    attempt: &BtDeviceAttempt, display: BtDeviceDisplay)
{
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let previous = bp.settings.bt_pair_origin.as_mut().and_then(|bound| bound.progress.take())
        .filter(|view| view.display == display && frame.saturating_sub(view.last_frame) <= 1);
    let fresh = previous.is_none();
    let mut progress = previous.unwrap_or_else(|| BtPairProgress {
        display, last_frame: frame, review: BtPairReviewInput::default(), pointer_armed: false,
    });
    progress.last_frame = frame;
    let screen = ctx.content_rect();
    let p = ui.painter().clone();
    let bg = if bp.is_steam_skin() { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let fg = if bp.is_steam_skin() { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    p.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(185));
    let layout = bt_pair_progress_layout_for(i18n::language(), &p, screen.intersect(p.clip_rect()),
        f.s, bt_pair_text_scale(bp, ctx), bp.settings.bt_pair_origin.as_ref(), &session.mac, display);
    let blocked = bt_pair_review_transition(bp, ctx, &mut progress.review, &mut progress.pointer_armed,
        fresh, layout.as_ref().map(|view| view.geometry));
    let cancel = Id::unique(("bt-pair-progress-cancel", attempt.operation));
    bp.focus.current = Some(cancel);
    bp.preferred = Some(cancel);
    let mut clicked = false;
    if let Some(view) = layout {
        let scroll = Id::unique(("bt-pair-progress-scroll", attempt.operation));
        bt_pair_paint_review(ui, f, &mut progress.review, scroll, &view, &p, bg, fg);
        if let Some((rect, label)) = view.geometry.buttons[0].zip(view.labels[0].clone()) {
            let controller = bp.focus.controller_press_on(cancel);
            let hit = bp.focus.item(ui, cancel, rect, view.geometry.card, Place::Bar);
            clicked = hit.activated && (controller || progress.pointer_armed);
            bt_pair_paint_button(&p, f, rect, label, hit.focused, fg);
        }
    }
    if !blocked && (clicked || bt_pair_escape(ui)) && radio_settings_action(bp, f, ctx, BLUETOOTH, scope)
        // A native request can arrive after the render's initial snapshot.
        // Never replay the old progress input into that newly owned view.
        && session.active() && session.visible_prompt().is_none()
    {
        session.cancel();
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        // The next owning draw performs exactly one same-row return. Keep
        // progress ownership until then so duplicate Back cannot pop Settings.
        if let Some(bound) = bp.settings.bt_pair_origin.as_mut() { bound.progress = Some(progress); }
        ctx.request_repaint();
        return;
    }
    if !ui.input(|i| i.pointer.any_down()) { progress.pointer_armed = true; }
    if let Some(bound) = bp.settings.bt_pair_origin.as_mut() {
        bound.progress = Some(progress);
    }
}

pub(super) fn show_bt_pair_modal(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) -> bool {
    // Keep a completed ordinary connection's pre-action sample retired even
    // while another modal is painted. A Pair origin first restores its
    // existing session-scoped focus, then the ordinary rows refresh.
    let current_scope = RadioSettingsVisit::current(bp, f, ui.ctx());
    let body_visit = observe_bt_device_visit(bp, f, ui.ctx(), current_scope);
    if bp.settings.bt_pair_session.is_none() {
        refresh_after_bt_device_terminal(bp, ui.ctx(), current_scope, body_visit);
    }
    if show_bt_forget_modal(bp, ui, f) { return true; }
    let Some(session) = bp.settings.bt_pair_session.clone() else { return false };
    if bp.settings.section != BLUETOOTH || bp.settings.bluetooth_overview_parent.is_some() {
        bp.settings.cancel_bt_pair(); return false;
    }
    let prompt = session.visible_prompt();
    let lease = bp.settings.bt_pair_origin.as_ref().is_some_and(|bound|
        bound.owns_session(&session) && bound.current_parent(bp) && bound.scope == current_scope
            && prompt.as_ref().is_none_or(|prompt|
                prompt.mac.eq_ignore_ascii_case(&bound.ticket.target.mac)));
    if !lease {
        if let Some(prompt) = prompt { session.answer_unavailable(prompt.id); }
        bp.settings.cancel_bt_pair();
        bp.osk.reset_focus();
        restore_bt_pair_origin(bp, bt_forget_refresh_origin());
        return true;
    }
    if !session.active() {
        let shown = bp.settings.bt_pair_modal.is_some()
            || bp.settings.bt_pair_origin.as_ref().is_some_and(|bound| bound.progress.is_some());
        let restored = restore_closed_bt_pair(bp, ui.ctx(), &session, current_scope, shown, Instant::now());
        bp.settings.cancel_bt_pair();
        return restored;
    }
    ui.ctx().request_repaint_after(Duration::from_millis(150));
    let Some(prompt) = prompt else {
        let closed_prompt = bp.settings.bt_pair_modal.take().is_some();
        if let Some(attempt) = current_bt_device_attempt(ui.ctx())
            && let Some(display) = bp.settings.bt_pair_origin.as_ref()
                .and_then(|bound| bound.progress_display(&attempt, current_scope, body_visit))
        {
            if closed_prompt { bp.osk.reset_focus(); }
            show_bt_pair_progress(bp, ui, f, &session, current_scope, &attempt, display);
            return true;
        }
        if closed_prompt || bp.settings.bt_pair_origin.as_mut().and_then(|bound| bound.progress.take()).is_some() {
            restore_closed_bt_pair(bp, ui.ctx(), &session, current_scope, true, Instant::now());
            return true;
        }
        return false;
    };
    if let Some(bound) = bp.settings.bt_pair_origin.as_mut() { bound.progress = None; }
    let cancel = Id::unique(("bt-pair-cancel", prompt.id));
    let confirm = Id::unique(("bt-pair-confirm", prompt.id));
    let mut modal = match bp.settings.bt_pair_modal.take() {
        Some(mut m) if m.prompt.id == prompt.id => {
            // DisplayPasskey updates the entered count without creating a new dialog.
            m.prompt = prompt;
            m
        }
        _ => BtPairModal::new(prompt),
    };
    use bluez_manager::BtPairPromptKind::*;
    if modal.prompt.kind.input() {
        show_bt_pair_entry(bp, ui, f, &session, current_scope, modal);
        return true;
    }
    let can_confirm = !matches!(modal.prompt.kind, DisplayPasskey { .. });
    let screen = ui.ctx().content_rect();
    let p = ui.painter().clone();
    let steam = bp.is_steam_skin();
    let bg = if steam { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let fg = if steam { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    p.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(185));
    let name: String = modal.prompt.device_name.chars().filter(|c| !c.is_control()).collect();
    let (title, value, challenge, instructions) = match modal.prompt.kind {
        RequestPasskey | RequestPinCode => unreachable!("handled by input modal"),
        ConfirmPasskey(key) => (t!("Confirm Bluetooth pairing"), "", Some(bluez_manager::format_passkey_six_digits(key)),
            t!("Check that both devices show the same code.").to_owned()),
        AuthorizeJustWorks => (t!("Confirm Bluetooth pairing"), t!("Pair this device?"), None,
            t!("This device has no comparison code.").to_owned()),
        DisplayPasskey { passkey, entered } => (t!("Type this code on the keyboard"), "",
            Some(bluez_manager::format_passkey_six_digits(passkey)),
            t!("Digits entered: {entered}/6. Press Enter when done.", entered = entered)),
    };
    let layout = bt_pair_review_layout(&p, screen.intersect(p.clip_rect()), f.s, bt_pair_text_scale(bp, ui.ctx()),
        &[(title, 23.0), (&name, 19.0), (value, 23.0), (&instructions, 17.0)],
        &modal.prompt.mac, challenge.as_deref(), false, [Some(t!("Cancel")), can_confirm.then(|| t!("Pair"))]);
    let fresh = bt_pair_review_frame(bp, ui.ctx(), &mut modal, layout.as_ref().map(|view| view.geometry));
    bp.focus.current = Some(pair_focus(fresh, bp.focus.current, cancel, can_confirm.then_some(confirm)));
    bp.preferred = Some(cancel);
    let mut choices = [false; 2];
    if let Some(view) = layout {
        bt_pair_paint_review(ui, f, &mut modal.review, Id::unique(("bt-pair-review-scroll", modal.prompt.id)), &view, &p, bg, fg);
        for (i, (id, rect)) in [cancel, confirm].into_iter().zip(view.geometry.buttons).enumerate() {
            let Some((rect, label)) = rect.zip(view.labels[i].clone()) else { continue };
            let controller = bp.focus.controller_press_on(id);
            let hit = bp.focus.item(ui, id, rect, view.geometry.card, Place::Bar);
            choices[i] = !fresh && hit.activated && (controller || modal.pointer_armed);
            bt_pair_paint_button(&p, f, rect, label, hit.focused, fg);
        }
    }
    if let Some(choice) = if bt_pair_escape(ui) { Some(bluez_manager::BtPairDecision::Reject) }
        else { pair_choice(fresh, choices[0], choices[1], can_confirm) } {
        if choice == bluez_manager::BtPairDecision::Reject { session.answer_cancelled(modal.prompt.id); }
        else { session.answer(modal.prompt.id, choice); }
        restore_closed_bt_pair(bp, ui.ctx(), &session, current_scope, true, Instant::now());
    } else {
        if fresh { bp.focus.current = Some(cancel); }
        if !ui.input(|i| i.pointer.any_down()) { modal.pointer_armed = true; }
        modal.fresh = false;
        bp.settings.bt_pair_modal = Some(modal);
    }
    true
}

// Cancel is the initial focus. Closing the keyboard with Done is not consent
// to send a code: only a separate press on Pair answers the Agent1 request.
fn show_bt_pair_entry(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame,
    session: &std::sync::Arc<bluez_manager::BtPairSession>, scope: RadioSettingsVisit, mut modal: BtPairModal) {
    use bluez_manager::{BtPairDecision, BtPairPromptKind};
    use crate::bigpicture::osk;
    let id = modal.prompt.id;
    let kind = modal.prompt.kind;
    let Some(mut entry) = session.take_entry(id) else {
        restore_closed_bt_pair(bp, ui.ctx(), session, scope, true, Instant::now());
        return;
    };
    let (cancel, edit, confirm) = (Id::unique(("bt-input-cancel", id)),
        Id::unique(("bt-input-edit", id)), Id::unique(("bt-input-submit", id)));
    let valid = kind.accepts_text(&entry.text);
    let screen = ui.ctx().content_rect();
    let p = ui.painter().clone();
    let steam = bp.is_steam_skin();
    let bg = if steam { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let fg = if steam { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let text_scale = bt_pair_text_scale(bp, ui.ctx());
    p.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(185));
    let frame = ui.ctx().cumulative_frame_nr();
    if std::mem::take(&mut modal.review.editor_back_pending) {
        modal.review.editor_back_frame = Some(frame);
    }
    let esc = modal.review.editor_back_frame != Some(frame) && bt_pair_escape(ui);
    let editing = entry.editing;
    let mut decision = None;
    let mut keyboard = None;
    let mut close = false;
    if esc {
        if editing {
            close = true; // Escape, like B, closes only the editing layer.
            modal.review.editor_back_frame = Some(frame);
        } else {
            decision = Some(BtPairDecision::Reject);
        }
    } else if editing {
        bp.osk.sync_target(edit, &entry.text);
        bp.osk.allow_pinyin(false);
        // Do not normalize partial/oversized pasted credentials into valid ones.
        ui.ctx().input_mut(|i| i.events.retain(|e| match e {
            egui::Event::Text(v) | egui::Event::Paste(v) => kind.permits_draft(v),
            _ => true,
        }));
        let before = entry.text.clone();
        osk::edit_physical_segment(&mut bp.osk, &mut entry.text, ui.ctx(), false, false, false, false);
        if !kind.permits_draft(&entry.text) { entry.text = before; }
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let press = bp.focus.take_press();
        let input = osk::OskInput { confirm: !enter && press, dir: bp.focus.last_dir,
            x: f.x, y: f.y, lt: f.lt, rt: f.rt, lb: f.lb, rb: f.rb, ..Default::default() };
        close = enter;
        for action in osk::draw_overlay(&mut bp.osk, ui, &f.t, f.s, screen, f.now, t!("Done"), input) {
            if let osk::OverlayAction::Char(c) = &action {
                let mut buf = [0; 4];
                if !kind.permits_draft(c.encode_utf8(&mut buf)) { continue; }
            }
            let cap = if kind == BtPairPromptKind::RequestPasskey { 6 } else { 16 };
            let out = osk::apply_overlay_action(&mut bp.osk, &mut entry.text, action, Some(cap), false);
            // Never perform clipboard, function-key, or other external side effects.
            if out.hide || out.submitted { close = true; break; }
        }
        // Use this pass's real painted keyboard viewport; both dock positions
        // and a partially visible opening keyboard have distinct geometry.
        keyboard = osk::painted_keyboard_rect(ui.ctx());
    }
    let bounds = bt_pair_uncovered_review(screen.intersect(p.clip_rect()), keyboard);
    let title = if kind == BtPairPromptKind::RequestPasskey { t!("Enter the 6-digit Bluetooth passkey") }
        else { t!("Enter the Bluetooth PIN (1–16 printable ASCII characters)") };
    let name: String = modal.prompt.device_name.chars().filter(|c| !c.is_control()).collect();
    let labels = if editing { [None, None] } else { [Some(t!("Cancel")), Some(t!("Pair"))] };
    let layout = bt_pair_review_layout(&p, bounds, f.s, text_scale, &[(title, 22.0), (&name, 19.0)],
        &modal.prompt.mac, None, true, labels);
    let fresh = bt_pair_review_frame(bp, ui.ctx(), &mut modal, layout.as_ref().map(|view| view.geometry));
    if modal.fresh { bp.focus.redirect_direction(cancel); }
    if !editing {
        if ![Some(cancel), Some(edit), valid.then_some(confirm)].contains(&bp.focus.current)
            || bp.focus.current.is_none() { bp.focus.redirect_direction(cancel); }
        bp.preferred = Some(cancel);
    }
    if let Some(view) = layout {
        bt_pair_paint_review(ui, f, &mut modal.review, Id::unique(("bt-pair-review-scroll", modal.prompt.id)), &view, &p, bg, fg);
        let g = view.geometry;
        let field = g.field.expect("input review reserves its own field");
        let mut field_focused = editing;
        if !editing && decision.is_none() {
            // Keep the input and actions on the same visible fixed geometry.
            // Invalid input may still be edited but has no Pair hit target.
            for (key, rect, button) in [(cancel, g.buttons[0], Some(0)), (edit, Some(field), None),
                (confirm, g.buttons[1], Some(1))] {
                let Some(rect) = rect else { continue };
                let enabled = key != confirm || valid;
                let controller = bp.focus.controller_press_on(key);
                let hit = enabled.then(|| bp.focus.item(ui, key, rect, g.card, Place::Bar));
                let focused = hit.as_ref().is_some_and(|h| h.focused);
                if let Some(label) = button.and_then(|i| view.labels[i].clone()) {
                    bt_pair_paint_button(&p, f, rect, label, focused, if enabled { fg } else { f.t.text_dim });
                } else if key == edit {
                    field_focused = focused;
                }
                if decision.is_none() && !fresh && (controller || modal.pointer_armed)
                    && hit.is_some_and(|h| h.activated)
                {
                    if key == cancel { decision = Some(BtPairDecision::Reject); }
                    if key == edit { entry.editing = true; bp.osk.reset_focus(); }
                    if key == confirm { decision = kind.submit(std::mem::take(&mut entry.text)); }
                }
            }
        }
        p.rect_filled(field, paint::radius(5.0 * f.s),
            if field_focused && !editing { f.t.accent } else { f.t.surface_hover });
        let mask = "•".repeat(entry.text.len());
        let body = if mask.is_empty() { t!("Enter code") } else { mask.as_str() };
        let text = bt_pair_fit(&p, body, w::font_semibold(20.0 * f.s * text_scale),
            field.size() - vec2(2.0 * view.gap, view.gap), mask.is_empty());
        bt_pair_centered(&p, field, text, if field_focused && !editing { f.t.on_accent } else { fg });
    }
    if close {
        bp.osk.reset_focus();
        entry.editing = false;
        modal.pointer_armed = false;
        modal.review.geometry = None;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.focus.redirect_direction(edit);
        ui.ctx().request_repaint();
    }
    if let Some(decision) = decision {
        if decision == BtPairDecision::Reject { session.answer_cancelled(id); }
        else { session.answer(id, decision); }
        restore_closed_bt_pair(bp, ui.ctx(), session, scope, true, Instant::now());
    } else if session.return_entry(id, entry) {
        modal.fresh = false;
        if !ui.input(|i| i.pointer.any_down()) { modal.pointer_armed = true; }
        bp.settings.bt_pair_modal = Some(modal);
    } else {
        restore_closed_bt_pair(bp, ui.ctx(), session, scope, true, Instant::now());
    }
}

// Pure input ownership rules, shared with off-device fixtures.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_y_route(open: bool, y: bool) -> (bool, bool) { (open && y, !open && y) }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_mask(text: &str, visible: bool) -> String {
    if visible { text.to_owned() } else { "•".repeat(text.chars().count()) }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_retry_focus(bp: &mut BigPicture, active_field: u8) {
    let field = wifi_field(active_field);
    bp.osk.reset_focus();
    bp.focus.redirect_direction(field);
    bp.preferred = Some(field);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_back_layer(open: &mut bool) -> bool {
    // true means close the dialog and restore its original row.
    !std::mem::take(open)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_field(field: u8) -> Id { Id::unique(("bp-wifi-edit", field)) }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn restore_wifi_origin(bp: &mut BigPicture, origin: &WifiOrigin) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let target = origin.resolve(&bp.sys_status.controls.wifi_networks, &bp.sys_status.controls.saved_wifi);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let target = origin.resolve(&[], &[]); // No NetworkManager controls on this host.
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    restore_modal_origin(bp, target);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn wifi_back(bp: &mut BigPicture) -> bool {
    let Some(mut modal) = bp.settings.wifi_modal.take() else { return false };
    let origin = match &mut modal {
        WifiModalState::Connect { osk_open, active_field, origin, .. } => {
            if !wifi_back_layer(osk_open) {
                bp.osk.reset_focus();
                let field = wifi_field(*active_field);
                bp.focus.current = Some(field);
                bp.preferred = Some(field);
                bp.settings.wifi_modal = Some(modal);
                return true;
            }
            origin
        }
        WifiModalState::ForgetConfirm { origin, .. } => origin,
    };
    bp.osk.reset_focus();
    restore_wifi_origin(bp, origin);
    true
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_join_receipt_feedback(
    result: Result<(), crate::bigpicture::system::RadioError>,
    lang: i18n::Lang,
) -> &'static str {
    use crate::bigpicture::system::RadioError;
    match result {
        Err(RadioError::Unavailable) => t!("Wireless control unavailable.", @lang lang),
        Err(RadioError::SshSessionActive) => t!("Wi-Fi changes blocked while SSH is active", @lang lang),
        // A successful receipt without the exact visible AP is not success;
        // Unconfirmed does not identify a particular failure or authentication reason.
        Ok(()) | Err(RadioError::Unconfirmed | RadioError::None) =>
            t!("Could not connect. Check the network and try again.", @lang lang),
    }
}

#[cfg(test)]
#[test]
fn m55i_wifi_terminal_receipt_preserves_typed_localized_feedback() {
    use crate::bigpicture::system::RadioError;
    for lang in i18n::Lang::ALL {
        let unavailable = wifi_join_receipt_feedback(Err(RadioError::Unavailable), lang);
        let uncertain = wifi_join_receipt_feedback(Err(RadioError::Unconfirmed), lang);
        let blocked = wifi_join_receipt_feedback(Err(RadioError::SshSessionActive), lang);
        assert_eq!(unavailable, t!("Wireless control unavailable.", @lang lang));
        assert_eq!(uncertain, t!("Could not connect. Check the network and try again.", @lang lang));
        assert_eq!(blocked, t!("Wi-Fi changes blocked while SSH is active", @lang lang));
        assert_ne!(unavailable, uncertain);
        assert_ne!(blocked, unavailable);
        assert_ne!(blocked, uncertain);
        assert_eq!(wifi_join_receipt_feedback(Ok(()), lang), uncertain);
        assert_eq!(wifi_join_receipt_feedback(Err(RadioError::None), lang), uncertain);
    }
    // B still closes the keyboard before retiring the dialog; Y remains
    // owned by the currently open layer and is not converted to a receipt.
    let mut open = true;
    assert_eq!(wifi_y_route(open, true), (true, false));
    assert!(!wifi_back_layer(&mut open));
    assert!(!open);
    assert_eq!(wifi_y_route(open, true), (false, true));
    assert!(wifi_back_layer(&mut open));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn wifi_admission_feedback(reason: &str) -> String {
    match reason {
        "Blocked while an SSH session is active" => t!("Wi-Fi changes blocked while SSH is active").into(),
        "Another Wi-Fi change is pending." => t!("Another Wi-Fi change is pending.").into(),
        "Unavailable" => t!("Unavailable").into(),
        _ => t!("Wi-Fi connection not confirmed.").into(),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_confirm_field_top(s: f32, heading: f32, detail: Option<f32>) -> f32 {
    (62.0 * s).max(32.0 * s + heading + detail.map_or(0.0, |h| h + 4.0 * s))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_confirm_ap_detail(origin: &WifiOrigin, rows: &[net_diag::WifiNetwork]) -> Option<String> {
    let ap = &rows[origin.ap_index(rows)?];
    // Project strength and band from the exact live AP, not from another
    // same-named network or from a remembered password dialog.
    let band = ap.band.label();
    match (band.is_empty(), ap.signal) {
        (true, None) => None,
        (true, Some(signal)) => Some(format!("{signal}%")),
        (false, None) => Some(band.to_owned()),
        (false, Some(signal)) => Some(format!("{band} \u{00b7} {signal}%")),
    }
}

// Only a hidden protected network has two editable fields. This is also the
// target policy for physical/virtual Tab and for previously retained focus.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_edit_target(hidden: bool, open: bool, requested: u8) -> u8 {
    if !hidden { 1 } else if open { 0 } else { requested.min(1) }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_change_hidden_mode(open: &mut bool, psk: &mut String, show: &mut bool, active: &mut u8,
    error: &mut Option<String>) {
    let secret_error = error.as_deref().is_some_and(|message|
        message == t!("Enter a password or select an open network.")
            || net_diag::validate_wifi_psk(psk).err() == Some(message));
    *open = !*open;
    psk.clear();
    *show = false;
    *active = wifi_edit_target(true, *open, 1);
    // Retire a password-specific error, not an independent SSID/radio error.
    if *open && secret_error { *error = None; }
}

// Fit the active field and its inline feedback in the same pass as the
// actual OSK, including the animated panel, scaling and floating layouts.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_edit_strip(bounds: Rect, keyboard: Option<Rect>, scale: f32, error: bool) -> Option<(Rect, Option<Rect>)> {
    let free = bt_pair_uncovered_review(bounds, keyboard);
    if !free.is_finite() || !free.is_positive() { return None; }
    let width = (620.0 * scale).min(free.width());
    let gap = (5.0 * scale).min(free.height() * 0.025);
    let field_h = (46.0 * scale).min((free.height() - 2.0 * gap) * if error { 0.55 } else { 1.0 });
    let note_h = if error { (45.0 * scale).min((free.height() - field_h - 3.0 * gap).max(0.0)) } else { 0.0 };
    let total = field_h + if error { gap + note_h } else { 0.0 };
    let left = free.center().x - width * 0.5;
    let top = free.center().y - total * 0.5;
    let field = Rect::from_min_size(pos2(left, top), vec2(width, field_h));
    let note = error.then(|| Rect::from_min_size(pos2(left, field.bottom() + gap), vec2(width, note_h)));
    Some((field, note))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct WifiJoinControls<'a> {
    hidden: bool,
    open: &'a mut bool,
    password: &'a mut String,
    revealed: &'a mut bool,
    active: &'a mut u8,
    editing: &'a mut bool,
    error: &'a mut Option<String>,
}

// Register the live field and buttons once. The Open switch comes first so
// revoked password targets cannot collect a pointer or pad edge this pass.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_join_controls(bp: &mut BigPicture, ui: &Ui, row: Rect, card: Rect, s: f32,
    theme: &::ui::Theme, now: f64, radius: CornerRadius, text_col: Color32,
    can_edit: bool, x: bool, toggle_visibility: bool, controls: WifiJoinControls<'_>) -> bool {
    let WifiJoinControls { hidden, open: open_network, password: psk, revealed: show_psk,
        active: active_field, editing: osk_open, error } = controls;
    let (field_h, field_w) = (row.height(), row.width());
    let screen = ui.ctx().content_rect().intersect(ui.clip_rect());
    let p = ui.painter();
    let mut submit = false;
    let toggle_w = (165.0 * s).min(row.width() * 0.42);
    let psk_rect = Rect::from_min_max(row.min, pos2(row.right() - toggle_w - 8.0 * s, row.bottom()));
    let field = wifi_field(1);
    let toggle = Id::unique("wifi-show-password");
    let connect = Id::unique("wifi-submit");
    let open_id = Id::unique("wifi-hidden-open");
    let retired = hidden && *open_network && [Some(field), Some(toggle)].contains(&bp.focus.current);
    if retired {
        bp.focus.take_press();
        bp.focus.redirect_direction(open_id);
    } else if ![Some(wifi_field(0)), Some(field), Some(toggle), Some(connect), Some(open_id)].contains(&bp.focus.current) {
        bp.focus.current = Some(wifi_field(*active_field));
    }
    bp.preferred = Some(wifi_field(*active_field));
    let toggle_rect = Rect::from_min_max(pos2(row.right() - toggle_w, row.top()), row.max);
    let connect_rect = Rect::from_min_size(pos2(row.left(), card.bottom() - field_h - 12.0 * s), vec2(field_w, field_h));
    let mut mode_changed = false;
    if hidden {
        let opt = Rect::from_min_size(pos2(row.left(), connect_rect.top() - field_h - 6.0 * s), vec2(field_w, field_h));
        let hit = bp.focus.item(ui, open_id, opt, screen, Place::Bar);
        if hit.activated && can_edit {
            wifi_change_hidden_mode(open_network, psk, show_psk, active_field, error);
            *osk_open = false;
            bp.osk.reset_focus();
            bp.focus.take_press();
            bp.focus.redirect_direction(if *open_network { open_id } else { field });
            bp.preferred = Some(wifi_field(*active_field));
            mode_changed = true;
            ui.ctx().request_repaint();
        }
        p.rect_filled(opt, radius, if hit.focused { theme.accent } else { theme.surface_hover });
        let mark = if *open_network { "[x]" } else { "[ ]" };
        p.text(opt.center(), Align2::CENTER_CENTER, format!("{mark} {}", t!("Open network (no password)")),
            w::font_semibold(18. * s), if hit.focused { theme.on_accent } else { text_col });
    }
    let has_secret = !hidden || !*open_network;
    if has_secret && can_edit {
        let hit = bp.focus.item(ui, field, psk_rect, screen, Place::Bar);
        if hit.focused { *active_field = 1; }
        if !mode_changed && (hit.activated || (hit.focused && x)) {
            *active_field = 1;
            *osk_open = true;
        }
    }
    for (id, rect, label) in [(toggle, toggle_rect, if *show_psk { t!("Hide password") } else { t!("Show password") }),
        (connect, connect_rect, t!("Connect"))] {
        if id == toggle && !has_secret { continue; }
        let hit = bp.focus.item(ui, id, rect, screen, Place::Bar);
        p.rect_filled(rect, radius, if hit.focused { theme.accent } else { theme.surface_hover });
        p.text(rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(18. * s),
            if hit.focused { theme.on_accent } else { text_col });
        if !mode_changed && can_edit && hit.activated {
            if id == toggle { if !toggle_visibility && !*open_network { *show_psk = !*show_psk; } }
            else { submit = true; }
        }
    }
    if has_secret {
        p.rect_filled(psk_rect, radius, theme.surface_hover);
        let psk_active = !hidden || *active_field == 1;
        if psk_active {
            p.rect_stroke(psk_rect, radius, egui::Stroke::new(2.0, theme.accent), egui::StrokeKind::Inside);
        }
        let masked_psk = wifi_mask(psk, *show_psk);
        crate::bigpicture::osk::paint_single_line_field(
            p,
            psk_rect.shrink2(vec2(12.0 * s, 6.0 * s)),
            &masked_psk,
            t!("Password"),
            w::font_semibold(19.0 * s),
            theme,
            now,
            psk_active,
            if psk_active { bp.osk.caret } else { psk.chars().count() },
            psk_active && bp.osk.selected_all,
        );
    }
    submit
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_join_security(configured: net_diag::WifiSecurity, hidden: bool, open: bool) -> (net_diag::WifiSecurity, bool) {
    let mode = if hidden && open { net_diag::WifiSecurity::Open } else { configured };
    (mode, mode.requires_password())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_edit_physical(state: &mut crate::bigpicture::osk::OskState, ctx: &egui::Context, hidden: bool,
    open: bool, active: &mut u8, ssid: &mut String, psk: &mut String) {
    loop {
        *active = wifi_edit_target(hidden, open, *active);
        let password = *active == 1;
        let target = if password { &mut *psk } else { &mut *ssid };
        state.sync_target(wifi_field(*active), target);
        let (_, tab) = crate::bigpicture::osk::edit_physical_segment(
            state, target, ctx, false, false, !password, hidden && !open);
        if tab == 0 { break; }
        *active = wifi_edit_target(hidden, open, *active ^ 1);
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_edit_action(state: &mut crate::bigpicture::osk::OskState, hidden: bool, open: bool,
    active: &mut u8, ssid: &mut String, psk: &mut String, action: crate::bigpicture::osk::OverlayAction)
    -> crate::bigpicture::osk::EditOutcome
{
    *active = wifi_edit_target(hidden, open, *active);
    let password = *active == 1;
    let target = if password { psk } else { ssid };
    let max = if password { net_diag::MAX_WIFI_PSK_BYTES } else { net_diag::MAX_WIFI_SSID_BYTES };
    state.sync_target(wifi_field(*active), target);
    let out = crate::bigpicture::osk::apply_overlay_action(state, target, action, Some(max), false);
    if out.tab_dir != 0 { *active = wifi_edit_target(hidden, open, *active ^ 1); }
    out
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_paint_editor(ui: &Ui, state: &crate::bigpicture::osk::OskState, theme: &::ui::Theme, now: f64, s: f32,
    radius: CornerRadius, bg: Color32, display: &str, hint: &str, error: Option<&str>) -> Option<(Rect, Option<Rect>)> {
    use crate::bigpicture::osk;
    let clip = ui.ctx().content_rect().intersect(ui.clip_rect());
    let (field, note) = wifi_edit_strip(clip, osk::painted_keyboard_rect(ui.ctx()), s, error.is_some())?;
    let p = ui.painter();
    let pf = p.with_clip_rect(field);
    pf.rect_filled(field, radius, theme.surface_hover);
    pf.rect_stroke(field, radius, egui::Stroke::new(2.0, theme.accent), egui::StrokeKind::Inside);
    let inner = field.shrink2(vec2((12.0*s).min(field.width()*0.04), (4.0*s).min(field.height()*0.05)));
    let font = w::font_semibold((19.0*s).min(inner.height()*0.70));
    osk::paint_single_line_field(&pf, inner, display, hint, font, theme, now, true, state.caret, state.selected_all);
    if let (Some(note), Some(msg)) = (note, error) {
        p.rect_filled(note, radius, bg);
        let text = bt_pair_fit(p, msg, w::font(16.0*s), note.size(), true);
        bt_pair_centered(p, note, text, theme.danger);
    }
    Some((field, note))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn show_wifi_modal(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    steam_skin: bool,
) -> bool {
    let Some(mut modal) = bp.settings.wifi_modal.take() else {
        return false;
    };
    let s = f.s;
    let screen = ui.ctx().content_rect();
    let p = ui.painter().clone();
    p.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(180));
    let bg = if steam_skin { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let text_col = if steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let dim_col = if steam_skin { steam_skin_settings::COLOR_TEXT_SECONDARY } else { f.t.text_dim };
    let radius = if steam_skin { CornerRadius::same(4) } else { paint::radius(14.0 * s) };

    match &mut modal {
        WifiModalState::ForgetConfirm { origin, scope, evidence, input, focus_confirm } => {
            if ui.ctx().will_discard() {
                bp.settings.wifi_modal = Some(modal);
                return true;
            }
            // Review is immutable. Even an otherwise valid reused UUID or
            // an exact same-named reconnect needs a fresh explicit review.
            if !radio_settings_action(bp, f, ui.ctx(), INTERNET, *scope)
                || !ui.is_visible() || !ui.is_enabled()
                || observed_wifi_forget(origin, &bp.sys_status.controls, bp.sys_status.visible_wifi_link()) != Some(*evidence)
            {
                bp.focus.take_press();
                if matches!(bp.page(), Page::Settings) && bp.settings.section == INTERNET {
                    restore_wifi_origin(bp, &WifiOrigin::Scan);
                }
                ui.ctx().request_repaint();
                return true;
            }
            let WifiOrigin::Forget { name, .. } = origin else {
                restore_wifi_origin(bp, &WifiOrigin::Scan); return true;
            };
            let card_w = (520.0 * s).min(screen.width() - 48.0 * s);
            let card_h = (220.0 * s).min(screen.height() - 48.0 * s);
            let card = Rect::from_center_size(screen.center(), vec2(card_w, card_h));
            p.rect_filled(card, radius, bg);
            p.rect_stroke(card, radius, egui::Stroke::new(1.5, f.t.border), egui::StrokeKind::Inside);
            paint::line(
                &p,
                pos2(card.left() + 28.0 * s, card.top() + 24.0 * s),
                Align2::LEFT_TOP,
                t!("Forget Wi-Fi network"),
                w::font_bold(24.0 * s),
                text_col,
                card.width() - 56.0 * s,
            );
            paint::line(
                &p,
                pos2(card.left() + 28.0 * s, card.top() + 70.0 * s),
                Align2::LEFT_TOP,
                name.as_str(),
                w::font(19.0 * s),
                dim_col,
                card.width() - 56.0 * s,
            );
            let btn_w = (card.width() - 72.0 * s) * 0.5;
            let btn_h = 52.0 * s;
            let btn_y = card.bottom() - btn_h - 22.0 * s;
            let cancel_rect = Rect::from_min_size(pos2(card.left() + 28.0 * s, btn_y), vec2(btn_w, btn_h));
            let forget_rect = Rect::from_min_size(pos2(cancel_rect.right() + 16.0 * s, btn_y), vec2(btn_w, btn_h));
            let cancel_id = Id::unique("bp-set-wifi-forget-cancel");
            let forget_id = Id::unique("bp-set-wifi-forget-confirm");
            let fresh = input.prior.is_none();
            if fresh {
                bp.focus.current = Some(cancel_id);
                bp.focus.take_press();
            } else if bp.focus.current != Some(cancel_id) && bp.focus.current != Some(forget_id) {
                bp.focus.current = Some(if *focus_confirm { forget_id } else { cancel_id });
            }
            bp.preferred = Some(cancel_id);
            let controller = bp.focus.controller_press_on(forget_id);
            let cancel_hit = bp.focus.item(ui, cancel_id, cancel_rect, screen, Place::Bar);
            let forget_hit = bp.focus.item(ui, forget_id, forget_rect, screen, Place::Bar);
            *focus_confirm = forget_hit.focused;
            p.rect_filled(cancel_rect, radius, if cancel_hit.focused { f.t.accent } else { f.t.surface_hover });
            p.rect_filled(forget_rect, radius, if forget_hit.focused { f.t.danger } else { f.t.surface_hover });
            p.text(
                cancel_rect.center(),
                Align2::CENTER_CENTER,
                t!("Cancel"),
                w::font_semibold(20.0 * s),
                if cancel_hit.focused { f.t.on_accent } else { text_col },
            );
            p.text(
                forget_rect.center(),
                Align2::CENTER_CENTER,
                t!("Forget"),
                w::font_semibold(20.0 * s),
                if forget_hit.focused { Color32::WHITE } else { f.t.danger },
            );
            let (pressed, down, released, inside, esc) = ui.input(|i| (
                i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released(),
                i.pointer.interact_pos().is_some_and(|p| forget_rect.contains(p)),
                i.key_pressed(egui::Key::Escape)));
            if esc || (!fresh && cancel_hit.activated) {
                restore_wifi_origin(bp, origin);
                return true;
            }
            let clicked = forget_hit.response.as_ref().is_some_and(|r|
                r.clicked_by(egui::PointerButton::Primary));
            let complete = forget_rect.is_positive() && forget_rect.is_finite()
                && screen.contains_rect(forget_rect) && ui.clip_rect().contains_rect(forget_rect);
            if !complete { *input = WifiForgetInput::default(); }
            let submit = complete && input.confirm(ui.ctx().cumulative_frame_nr(), forget_rect,
                forget_hit.focused, controller && forget_hit.activated, pressed, down, released,
                inside, clicked);
            if submit {
                // Consume the one-shot modal before passing the *current,
                // exactly reviewed* persisted UUID to the existing command.
                // Do not manufacture success from queue admission.
                let live = &bp.sys_status.controls;
                let allowed = radio_settings_action(bp, f, ui.ctx(), INTERNET, *scope)
                    && !ui.ctx().will_discard()
                    && observed_wifi_forget(origin, live, bp.sys_status.visible_wifi_link()) == Some(*evidence);
                let uuid = allowed.then(|| origin.profile_index(&live.saved_wifi))
                    .flatten().map(|index| live.saved_wifi[index].uuid.clone());
                if let Some(uuid) = uuid {
                    bp.settings.wifi_card_attempt = None;
                    bp.system.forget_saved_wifi(uuid, ui.ctx());
                } else {
                    f.actions.push(Action::Toast(t!("Wireless change not confirmed.").into()));
                }
                restore_wifi_origin(bp, &WifiOrigin::Scan);
                ui.ctx().request_repaint();
                return true;
            }
        }
        WifiModalState::Connect {
            ssid,
            security,
            hidden,
            psk,
            scope,
            active_field,
            osk_open,
            open_network,
            origin,
            scan_epoch,
            manual_retry,
            submitted_at,
            show_psk,
            error,
        } => {
            // Retire the previous user's draft before painting or accepting
            // either a key or a receipt on this visit.
            if !radio_settings_visit_live(bp, f, ui.ctx(), INTERNET, *scope) {
                bp.focus.take_press();
                bp.osk.reset_focus();
                restore_wifi_origin(bp, &WifiOrigin::Scan);
                return true;
            }
            let can_input = radio_settings_action(bp, f, ui.ctx(), INTERNET, *scope);
            if !can_input { *show_psk = false; }
            // Only accept a fresh receipt for this target. A previous status is not this job.
            if let Some((at, ticket)) = *submitted_at {
                let ctrl = &bp.sys_status.controls;
                if let Some(result) = ctrl.wifi_join_result(ticket, Instant::now()) {
                    let exact_visible = *hidden
                        || (ctrl.wifi_scan_device_ready && origin.confirmed_active(&ctrl.wifi_networks));
                    if result.is_ok() && exact_visible {
                        bp.osk.reset_focus(); restore_wifi_origin(bp, origin); return true;
                    }
                    *submitted_at = None;
                    if manual_retry.is_some() && origin.ap_index(&ctrl.wifi_networks)
                        .is_some_and(|ix| ctrl.wifi_saved_retry_available(
                            ticket, &ctrl.wifi_networks[ix].bssid, Instant::now()))
                    {
                        *manual_retry = Some(ticket);
                        let key = wifi_retry_visit_key(ui.ctx());
                        ui.ctx().data_mut(|d| d.insert_temp(key, (*scope, ticket)));
                    }
                    *error = Some(wifi_join_receipt_feedback(result, i18n::language()).into());
                    wifi_retry_focus(bp, *active_field);
                } else if at.elapsed() >= Duration::from_secs(25) {
                    *submitted_at = None;
                    *error = Some(t!("Wi-Fi connection not confirmed.").into());
                    wifi_retry_focus(bp, *active_field);
                }
                ui.ctx().request_repaint_after(Duration::from_millis(150));
            }
            let waiting = submitted_at.is_some();
            if !*hidden && !waiting {
                let live = &bp.sys_status.controls;
                let Some(index) = origin.ap_index(&live.wifi_networks) else {
                    bp.osk.reset_focus(); restore_wifi_origin(bp, &WifiOrigin::Scan); return true;
                };
                let target = &live.wifi_networks[index];
                if target.ssid != *ssid || target.security != *security
                    || manual_retry.is_some_and(|ticket|
                        !live.wifi_saved_retry_matches(ticket, &target.bssid, Instant::now()))
                {
                    bp.osk.reset_focus(); restore_wifi_origin(bp, &WifiOrigin::Scan); return true;
                }
                // Preserve editor contents only for the same unique live AP.
                // Bind to the current exact scan generation, never an index.
                *scan_epoch = Some(live.wifi_scan_epoch);
            }
            *active_field = wifi_edit_target(*hidden, *open_network, *active_field);
            let was_open = *osk_open;
            let (osk_space, toggle_visibility) = wifi_y_route(was_open, f.y && !waiting && can_input);
            let toggle_visibility = toggle_visibility && (!*hidden || (!*open_network && *active_field == 1));
            let mut submit = false;
            let card_w = (620.0 * s).min((screen.width() - 48.0 * s).max(1.0));
            let field_w = (card_w - 48.0 * s).max(1.0);
            let title = if *hidden {
                t!("Connect to hidden network").to_string()
            } else if manual_retry.is_some() {
                format!("{} \u{00b7} {}", t!("Re-enter password"), ssid)
            } else {
                format!("{} \u{00b7} {}", t!("Wi-Fi"), ssid)
            };
            let title = super::layout_wrapped(&p, &title, w::font_bold(22.0 * s), text_col, field_w, 3);
            let live = &bp.sys_status.controls;
            let detail = (!*hidden && live.wifi_scan_device_ready)
                .then(|| wifi_confirm_ap_detail(origin, &live.wifi_networks))
                .flatten()
                .map(|text| super::layout_wrapped(&p, &text, w::font(16.0 * s), dim_col, field_w, 1));
            let field_top = wifi_confirm_field_top(s, title.size().y, detail.as_ref().map(|g| g.size().y));
            let base = if *hidden { 350.0 } else { 236.0 };
            let card_h = (base - 62.0) * s + field_top;
            let card_top = screen.top() + ((screen.height() - card_h) * 0.5).max(0.0);
            let card = Rect::from_min_size(
                pos2(screen.center().x - card_w * 0.5, card_top),
                vec2(card_w, card_h),
            );
            let field_h = 46.0 * s;
            if !was_open {
                p.rect_filled(card, radius, bg);
                p.rect_stroke(card, radius, egui::Stroke::new(1.5, f.t.border), egui::StrokeKind::Inside);
                let title_pos = pos2(card.left() + 24.0 * s, card.top() + 18.0 * s);
                let detail_y = title_pos.y + title.size().y + 4.0 * s;
                p.galley(title_pos, title.clone(), text_col);
                if let Some(detail) = detail.as_ref() {
                    p.galley(pos2(title_pos.x, detail_y), detail.clone(), dim_col);
                }

                if toggle_visibility { *show_psk = !*show_psk; }
                let mut field_y = card.top() + field_top;
                if *hidden {
                    let ssid_rect = Rect::from_min_size(pos2(card.left() + 24.0 * s, field_y), vec2(field_w, field_h));
                    p.rect_filled(ssid_rect, radius, f.t.surface_hover);
                    if !waiting && can_input {
                        let hit = bp.focus.item(ui, wifi_field(0), ssid_rect, screen, Place::Bar);
                        if hit.focused { *active_field = 0; }
                        if hit.activated || (hit.focused && f.x) { *active_field = 0; *osk_open = true; }
                    }
                    let active = *active_field == 0;
                    if active {
                        p.rect_stroke(ssid_rect, radius, egui::Stroke::new(2.0, f.t.accent), egui::StrokeKind::Inside);
                    }
                    crate::bigpicture::osk::paint_single_line_field(
                        &p,
                        ssid_rect.shrink2(vec2(12.0 * s, 6.0 * s)),
                        ssid,
                        t!("Network name (SSID)"),
                        w::font_semibold(19.0 * s),
                        &f.t,
                        f.now,
                        active,
                        if active { bp.osk.caret } else { ssid.chars().count() },
                        active && bp.osk.selected_all,
                    );
                    field_y += field_h + 14.0 * s;
                }

                let row = Rect::from_min_size(pos2(card.left() + 24.0 * s, field_y), vec2(field_w, field_h));
                submit = wifi_join_controls(bp, ui, row, card, s, &f.t, f.now, radius, text_col,
                    !waiting && can_input, f.x, toggle_visibility, WifiJoinControls {
                        hidden: *hidden, open: open_network, password: psk, revealed: show_psk,
                        active: active_field, editing: osk_open, error,
                    });
                if let Some(err) = error.as_deref() {
                    paint::line(
                        &p,
                        pos2(card.left() + 24.0 * s, row.bottom() + 10.0 * s),
                        Align2::LEFT_TOP,
                        err,
                        w::font(16.0 * s),
                        f.t.danger,
                        field_w,
                    );
                }
            }

            if was_open && !waiting && can_input {
                let mut osk_input = crate::bigpicture::osk::OskInput::default();
                osk_input.dir = bp.focus.last_dir;
                osk_input.confirm = bp.focus.take_press();
                osk_input.x = f.x;
                osk_input.y = osk_space;
                osk_input.lt = f.lt; osk_input.rt = f.rt;
                osk_input.lb = f.lb; osk_input.rb = f.rb;
                let physical_submit = ui.input(|i| i.key_pressed(egui::Key::Enter));
                if physical_submit { osk_input.confirm = false; }
                wifi_edit_physical(&mut bp.osk, ui.ctx(), *hidden, *open_network, active_field, ssid, psk);
                // Auto docks against the undocked field, not last frame's
                // relocated strip (which would make it oscillate).
                let field_y = card.top() + field_top + if *hidden && *active_field == 1 { field_h + 14.0 * s } else { 0.0 };
                bp.osk.field_rect = Some(Rect::from_min_size(pos2(card.left() + 24.0 * s, field_y), vec2(field_w, field_h)));
                bp.osk.hover_haptics = f.app.prefs.osk_touchpad_haptics;
                // Allow the editor to consume Enter to finish preedit.
                let mut next = physical_submit && ui.input(|i| i.key_pressed(egui::Key::Enter));
                for action in crate::bigpicture::osk::draw_overlay(
                    &mut bp.osk, ui, &f.t, s, screen, f.now, if *hidden && *active_field == 0 && !*open_network { t!("Next") } else { t!("Connect") }, osk_input,
                ) {
                    let out = wifi_edit_action(&mut bp.osk, *hidden, *open_network, active_field, ssid, psk, action);
                    ui.ctx().request_repaint();
                    if out.hide {
                        *osk_open = false;
                        bp.osk.reset_focus();
                        bp.focus.current = Some(wifi_field(*active_field));
                        break;
                    }
                    next |= out.submitted;
                }
                if next && *osk_open {
                    if *hidden && *active_field == 0 {
                        if let Err(msg) = net_diag::validate_wifi_ssid(ssid) { *error = Some(msg.into()); }
                        else if *open_network { submit = true; }
                        else { *active_field = 1; *show_psk = false; *error = None; }
                    } else { submit = true; }
                }
            }
            if submit && !waiting && can_input {
                let (mode, needs_key) = wifi_join_security(*security, *hidden, *open_network);
                if let Err(msg) = net_diag::validate_wifi_ssid(ssid) {
                    *error = Some(msg.to_owned()); *active_field = 0;
                    bp.focus.current = Some(wifi_field(*active_field));
                } else if *hidden && !*open_network && psk.is_empty() {
                    *error = Some(t!("Enter a password or select an open network.").into());
                    *active_field = 1; *osk_open = false;
                    bp.focus.current = Some(wifi_field(1));
                } else if needs_key && let Err(msg) = net_diag::validate_wifi_psk(psk) {
                    *error = Some(msg.to_owned()); *active_field = 1;
                    bp.focus.current = Some(wifi_field(*active_field));
                } else if bp.sys_status.controls.wifi_busy {
                    *error = Some(t!("Another Wi-Fi change is pending.").into());
                } else if radio_settings_action(bp, f, ui.ctx(), INTERNET, *scope) {
                    let before = bp.sys_status.controls.wifi_receipt_epoch;
                    let accepted = if *hidden {
                        bp.system.connect_hidden_wifi(ssid.clone(), needs_key.then(|| psk.clone()), mode, ui.ctx())
                    } else {
                        let live = &bp.sys_status.controls;
                        let Some(index) = origin.ap_index(&live.wifi_networks) else {
                            bp.osk.reset_focus(); restore_wifi_origin(bp, &WifiOrigin::Scan); return true;
                        };
                        let target = &live.wifi_networks[index];
                        if target.ssid != *ssid || target.security != mode || target.in_use {
                            bp.osk.reset_focus(); restore_wifi_origin(bp, &WifiOrigin::Scan); return true;
                        }
                        if live.unavailable || live.pending_radio || !live.wifi_scan_device_ready {
                            Err("Unavailable")
                        } else {
                            let epoch = live.wifi_scan_epoch;
                            let bssid = target.bssid.clone();
                            *scan_epoch = Some(epoch);
                            bp.system.connect_wifi_ap(epoch, &bssid, ssid, mode,
                                needs_key.then(|| psk.clone()), *manual_retry, ui.ctx())
                        }
                    };
                    *show_psk = false;
                    match accepted {
                        Ok(ticket) => {
                            *osk_open = false;
                            if let Some(epoch) = *scan_epoch {
                                remember_wifi_card(bp, origin, *scope, ticket, epoch, before, ui.ctx());
                            }
                            *submitted_at = Some((Instant::now(), ticket));
                            *error = Some(if *hidden {
                                t!("Connecting… Back does not cancel the connection.").into()
                            } else { t!("Connecting…").into() });
                            bp.focus.current = Some(wifi_field(*active_field));
                            bp.osk.reset_focus();
                        }
                        Err(reason) => {
                            *error = Some(wifi_admission_feedback(reason));
                            if !*osk_open { wifi_retry_focus(bp, *active_field); }
                        }
                    }
                }
            }
            if was_open {
                // Consume input and the admission/error first. The painted
                // field, masking and prompt now belong to this same frame.
                let password = wifi_edit_target(*hidden, *open_network, *active_field) == 1;
                let display = if password { wifi_mask(psk, *show_psk) } else { ssid.clone() };
                let hint = if password { t!("Password") } else { t!("Network name (SSID)") };
                if *osk_open {
                    bp.osk.sync_target(wifi_field(*active_field), if password { psk } else { ssid });
                }
                if let Some((field, _)) = wifi_paint_editor(ui, &bp.osk, &f.t, f.now, s, radius, bg, &display, hint, error.as_deref()) {
                    // Keep the original AP heading/detail when there is room.
                    // On a short viewport they never displace the draft/error.
                    let clip = screen.intersect(ui.clip_rect());
                    let free = bt_pair_uncovered_review(clip, crate::bigpicture::osk::painted_keyboard_rect(ui.ctx()));
                    let height = title.size().y + detail.as_ref().map_or(0.0, |g| 4.0*s + g.size().y);
                    let at = pos2(field.left() + 12.0*s, field.top() - 8.0*s - height);
                    if at.y >= free.top() {
                        let head = p.with_clip_rect(free);
                        let dy = at.y + title.size().y + 4.0*s;
                        head.galley(at, title, text_col);
                        if let Some(detail) = detail { head.galley(pos2(at.x, dy), detail, dim_col); }
                    }
                }
            }
        }
    }

    bp.settings.wifi_modal = Some(modal);
    true
}

pub(super) fn network_details_root(bp: &BigPicture) -> bool {
    let available = bp.is_steam_skin()
        && matches!(bp.page(), Page::Settings)
        && bp.settings.section == INTERNET
        && !bp.osk_open()
        && !bp.settings.steam_theme_nav.is_open()
        && bp.settings.eject_confirm.is_none()
        && bp.settings.signout_guard.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let available = available && bp.settings.wifi_modal.is_none();
    available
}

fn network_details_visit(bp: &BigPicture) -> (u64,u64) {
    (bp.page_since.to_bits(),bp.page_focus_epoch)
}

pub(super) fn network_details_open(bp: &BigPicture) -> bool {
    network_details_root(bp) && bp.settings.network_details.is_open()
        && bp.settings.network_details.current_visit(network_details_visit(bp))
}

pub(super) fn enter_network_details(bp: &mut BigPicture) -> bool {
    let eligible = network_details_root(bp);
    let row_index = bp.settings.last_row_index;
    let rows = bp.scroller("rows");
    let (pos, target) = (rows.pos, rows.target);
    if !bp.settings.network_details.enter(eligible, row_index, pos, target) {
        return false;
    }
    begin_network_details_transition(bp);
    true
}

fn begin_network_details_transition(bp: &mut BigPicture) {
    let visit=network_details_visit(bp);
    bp.settings.network_details.bind_visit(visit);
    bp.settings.network_transition_focus = Some((network_details::back_id(), Some(0)));
    let scroller = bp.scroller("network-details");
    scroller.pos = 0.0;
    scroller.target = 0.0;
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn enter_connected_wifi_details(bp: &mut BigPicture, row: Id, origin: WifiDetailsOrigin) -> bool {
    if !network_details_root(bp) || bp.in_game() { return false; }
    let rows = bp.scroller("rows");
    let (pos, target) = (rows.pos, rows.target);
    if !bp.settings.network_details.enter_connected(row, origin, pos, target) { return false; }
    begin_network_details_transition(bp);
    true
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn reveal_network_return(bp: &mut BigPicture, row: Id) {
    bp.focus.take_press();
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    restore_modal_origin(bp, row);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn restore_connected_wifi_return(bp: &mut BigPicture, scope: RadioSettingsVisit, eligible: bool) {
    let Some(origin) = bp.settings.network_details.take_connected_return() else { return };
    let current = connected_wifi_card(&bp.sys_status);
    let scan = &bp.sys_status.controls.wifi_networks;
    let row = current.filter(|card| eligible && origin.scope == scope
        && card.association == Some(origin.association) && origin.ap.confirmed_active(scan))
        .map_or_else(network_details::entry_id, |card| card.row);
    reveal_network_return(bp, row);
}

pub(super) fn close_network_details(bp: &mut BigPicture) -> bool {
    if !network_details_open(bp) {
        return false;
    }
    let Some(parent) = bp.settings.network_details.back() else { return false };
    // Default to the stable entry until the root has its current account,
    // viewport and scan witnesses. Only the rebuilt root may restore an AP.
    let (row, index) = if bp.settings.network_details.has_connected_origin() {
        (network_details::entry_id(), None)
    } else { (parent.row, parent.row_index) };
    bp.settings.network_transition_focus = Some((row, index));
    bp.settings.rows_paused = Some(row);
    let scroller = bp.scroller("rows");
    scroller.pos = parent.scroll;
    scroller.target = parent.scroll_target;
    true
}

pub(super) fn apply_network_transition_focus(bp: &mut BigPicture) {
    if let Some((row, index)) = bp.settings.network_transition_focus.take() {
        if !network_details_root(bp) || !bp.settings.network_details.current_visit(network_details_visit(bp)) {
            bp.focus.take_press();
            bp.settings.network_details.clear();
            bp.settings.rows_paused=None;
            return;
        }
        if row == network_details::entry_id() {
            // A root receipt can rewrap while its details child is open.
            // Restore the saved scroll pose first, then let the root's actual
            // newly measured row reveal itself instead of pausing at old pixels.
            // The edge that closed the child cannot reopen it.
            bp.focus.take_press();
            bp.focus.redirect_direction(row);
            bp.settings.rows_paused = None;
        } else {
            bp.focus.current = Some(row);
            bp.focus.by_pointer = false;
        }
        bp.settings.last_focus = Some(row);
        bp.settings.last_row_index = index;
    }
}

#[test]
fn w52_m24c_network_return_reveals_reflowed_root_entry_without_reopening() {
    let mut bp = BigPicture::default();
    let entry = network_details::entry_id();
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 640.0));
    bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
    bp.open(Page::Settings,1.0);
    bp.settings.section=INTERNET;
    let visit=network_details_visit(&bp);
    bp.settings.network_details.bind_visit(visit);
    bp.settings.network_transition_focus = Some((entry, Some(0)));
    bp.settings.rows_paused = Some(entry);
    bp.scroller("rows").pos = 31.0;
    bp.scroller("rows").target = 48.0;
    bp.focus.current = Some(network_details::back_id());
    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        bp.focus.begin(ui, None, true);
        apply_network_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(entry));
        assert!(bp.focus.moved);
        assert!(!bp.focus.controller_press_on(entry));
        assert_eq!(bp.settings.last_row_index, Some(0));
        assert_eq!(bp.scroller("rows").pos, 31.0);
        assert_eq!(bp.scroller("rows").target, 48.0);
        // A large wrapped entry from the next layout must be followed,
        // without altering the old pose until the actual row is measured.
        let (top, bottom) = SettingsPageLayout::follow_row(
            &mut bp.settings.rows_paused, Some((entry, 280.0, 388.0)), false, false,
        ).expect("return must not pause the now-reflowed entry");
        let scroll = bp.scroller("rows");
        scroll.reveal(top, bottom, 180.0, 16.0 * 1.5);
        scroll.clamp(520.0, 180.0);
        assert!(scroll.target <= top && scroll.target + 180.0 >= bottom);
    });
    textures.finish(&mut output);
}

#[test]
fn w52_m24f_network_return_does_not_retarget_new_settings_visit() {
    let mut bp=BigPicture::default();
    bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
    bp.open(Page::Settings,1.0);
    bp.settings.section=INTERNET;
    let visit=network_details_visit(&bp);
    bp.settings.network_details.bind_visit(visit);
    bp.settings.network_transition_focus=Some((network_details::entry_id(),Some(0)));
    bp.page_focus_epoch=bp.page_focus_epoch.wrapping_add(1);
    let unrelated=Id::unique("new settings target");
    bp.focus.current=Some(unrelated);
    apply_network_transition_focus(&mut bp);
    assert_eq!(bp.focus.current,Some(unrelated));
    assert!(bp.settings.network_transition_focus.is_none());
    assert!(!bp.settings.network_details.current_visit(visit));
}

pub(super) fn bluetooth_overview_scope(bp: &BigPicture) -> bool {
    let available = bp.is_steam_skin()
        && matches!(bp.page(), Page::Settings)
        && bp.settings.section == BLUETOOTH
        && !bp.osk_open()
        && !bp.settings.steam_theme_nav.is_open()
        && bp.settings.eject_confirm.is_none()
        && bp.settings.signout_guard.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let available = available && bp.settings.wifi_modal.is_none();
    available
}

pub(super) fn enter_bluetooth_overview(bp: &mut BigPicture) -> bool {
    if !bluetooth_overview_scope(bp) || bp.settings.bluetooth_overview_parent.is_some() {
        return false;
    }
    // Retire active discovery and its sample. A non-scanning read already
    // in flight may finish in the child, which never starts a new probe.
    if bp.settings.bt_scan.take().is_some() {
        bp.settings.bt_cache = None;
        bp.settings.bt_rx = None;
    }
    let row_index = bp.settings.last_row_index;
    let rows = bp.scroller("rows");
    let (pos, target) = (rows.pos, rows.target);
    bp.settings.bluetooth_overview_parent = Some(BluetoothOverviewParent { row_index, pos, target });
    bp.settings.bluetooth_transition_focus = Some((bluetooth_overview::back_id(), Some(0)));
    let scroller = bp.scroller("bluetooth-overview");
    scroller.pos = 0.0;
    scroller.target = 0.0;
    true
}

pub(super) fn close_bluetooth_overview(bp: &mut BigPicture) -> bool {
    if !bluetooth_overview_scope(bp) {
        return false;
    }
    let Some(parent) = bp.settings.bluetooth_overview_parent.take() else { return false };
    let row = bluetooth_overview::entry_id();
    bp.settings.bluetooth_transition_focus = Some((row, parent.row_index));
    bp.settings.rows_paused = Some(row);
    let rows = bp.scroller("rows");
    rows.pos = parent.pos;
    rows.target = parent.target;
    true
}

pub(super) fn apply_bluetooth_transition_focus(bp: &mut BigPicture) {
    if let Some((row, index)) = bp.settings.bluetooth_transition_focus.take() {
        bp.focus.current = Some(row);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(row);
        bp.settings.last_row_index = index;
    }
}

pub(super) fn bluetooth_overview_cache(
    settings: &SettingsState, _now: Instant,
) -> Option<&(Instant, BluetoothProbeSnapshot)> {
    // Pure projection of the published snapshot; a child may only drain its
    // inherited read worker, never start one or start discovery.
    if settings.bt_rx.is_some() || settings.bt_scan.is_some() {
        return None;
    }
    settings.bt_cache.as_ref()
}

pub(super) fn show_bluetooth_overview(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32, now: Instant,
) -> bool {
    if !bluetooth_overview_scope(bp) || bp.settings.bluetooth_overview_parent.is_none() {
        return false;
    }
    let now = if bp.settings.bt_scan.is_none() {
        // Project and expire this receipt against the same clock that admitted it.
        drain_bluetooth_probe(&mut bp.settings, || now.max(Instant::now())).unwrap_or(now)
    } else {
        now
    };
    let cache = bluetooth_overview_cache(&bp.settings, now);
    let model = bluetooth_overview::project(cache, now);
    if let Some((sample_time, _)) = cache {
        let age = now.saturating_duration_since(*sample_time);
        // The cache can expire while no inputs are arriving. Only repaint the
        // existing view; don't enqueue a worker or touch the root scanner.
        for ttl in [bluetooth_overview::SIGNAL_TTL, bluetooth_overview::CACHE_TTL] {
            if age < ttl {
                ui.ctx().request_repaint_after(ttl - age);
            }
        }
    }
    let s = primitives::sanitize_scale(scale);
    let clip = view.intersect(ui.clip_rect());
    if !clip.is_positive() {
        return true;
    }
    let left = clip.left() + pad;
    let top = clip.top() + 8.0 * s;
    ui.painter().text(pos2(left, top), Align2::LEFT_TOP, t!("Bluetooth devices"),
        w::font_bold(38.0 * s), steam_skin_settings::COLOR_TEXT_PRIMARY);
    let body = Rect::from_min_max(
        pos2(left, (top + 68.0 * s).min(clip.bottom())),
        pos2((clip.right() - pad).max(left), (clip.bottom() - 6.0 * s).max(top + 68.0 * s)),
    ).intersect(clip);
    if !body.is_positive() {
        return true;
    }
    bp.preferred = Some(bluetooth_overview::back_id());
    let origin = body.top() - bp.scroller("bluetooth-overview").pos;
    let result = bluetooth_overview::draw(ui, &mut bp.focus, body,
        egui::Rangef::new(body.left(), body.right()), origin, s, ui.is_enabled(), Place::Page, &model);
    if result.action == Some(bluetooth_overview::OverviewAction::Back) {
        if close_bluetooth_overview(bp) {
            ui.ctx().request_repaint();
        }
        return true;
    }
    if ui.is_enabled() {
        let reveal = bp.focus.moved.then(|| bp.focus.focused()).flatten()
            .map(|(rect, _)| (rect.top() - origin, rect.bottom() - origin));
        let scroll = bp.scroller("bluetooth-overview");
        if ui.rect_contains_pointer(body) {
            scroll.target -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        if let Some((start, end)) = reveal {
            scroll.reveal(start, end, body.height(), 16.0 * s);
        }
        scroll.clamp(result.next_y - origin, body.height());
        scroll.step(ui);
    }
    true
}

// Keep existing cross-file Wi-Fi isolation tests source-compatible; production
// only passes the typed status, not a bool inferred from Wi-Fi or State::online.
#[cfg(test)]
impl From<bool> for super::super::steam_ui::chrome::SteamConnectionStatus {
    fn from(online: bool) -> Self {
        if online { Self::Online } else { Self::OfflineMode }
    }
}

pub(super) fn internet_account_row(
    status: impl Into<super::super::steam_ui::chrome::SteamConnectionStatus>,
) -> Row {
    Row::Info {
        label: t!("Internet").into(),
        value: status.into().label().into(),
    }
}

#[cfg(test)]
#[test]
fn w43_internet_row_uses_the_same_public_status_labels_as_the_header() {
    use super::super::steam_ui::chrome::SteamConnectionStatus as S;
    for (status, expected) in [
        (S::NotSignedIn, t!("Not connected")),
        (S::Connecting, t!("Connecting to Steam…")),
        (S::Online, t!("Connected to Steam")),
        (S::OfflineMode, t!("Offline mode")),
        (S::Reconnecting, t!("Reconnecting…")),
        (S::Pending, t!("Pending")),
        (S::NetworkUnreachable, t!("Network unreachable")),
        (S::ConnectionFailed, t!("Connection error")),
        (S::OnlineSignInRequired, t!("Sign in again to go online.")),
        (S::GoOnlineFailed, t!("Couldn't connect to Steam. Still offline.")),
    ] {
        let Row::Info { label, value } = internet_account_row(status) else {
            panic!("Steam connectivity is a read-only Internet status row");
        };
        assert_eq!(label, t!("Internet"));
        assert_eq!(value, expected);
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn internet_wifi_notice(ssh_session_active: bool, message: Option<&str>) -> Option<Row> {
    if ssh_session_active {
        Some(Row::Info {
            label: t!("SSH safety guard").into(),
            value: t!("Wi-Fi changes blocked while SSH is active").into(),
        })
    } else {
        message.map(|msg| Row::Info { label: t!("Wi-Fi status").into(), value: msg.into() })
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn aurora_default_wifi_rows<'a>(
    published: default_network_details::Wifi, broadcast_ssid: Option<&'a str>, signal: Option<u8>,
    unsettled: bool, current: Option<default_network_details::Association<'a>>,
    cached: Option<default_network_details::CachedRoutes<'a>>,
) -> [Row; 2] {
    use default_network_details::Wifi;
    // A pending operation can make the earlier Connected observation stale;
    // preserve definite disconnected/connecting/disabled states otherwise.
    let link = if published == Wifi::Connected && unsettled { Wifi::Unknown } else { published };
    let projection = default_network_details::project(link, broadcast_ssid, unsettled, current, cached);
    default_network_readout_rows(projection, signal)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn default_network_readout_rows(projection: default_network_details::RootWifiReadout<'_>, signal: Option<u8>) -> [Row; 2] {
    let status = scoped_wifi_status(projection.link, projection.ssid, signal);
    [
        Row::Info { label: t!("Wi-Fi").into(), value: status },
        Row::Info { label: t!("Network details").into(), value: projection.detail_value() },
    ]
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn scoped_default_network(
    link: default_network_details::Wifi,
    unsettled: bool,
    observed: Option<&net_diag::ScopedWifiReadback>,
) -> (default_network_details::RootWifiReadout<'_>, Option<&net_diag::ScopedWifiReadback>) {
    default_network_details::project_bound(link, unsettled, observed)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[allow(clippy::too_many_arguments)]
fn refresh_internet_root_details(
    system: &mut crate::bigpicture::system::SystemMonitor,
    status: &crate::bigpicture::system::SystemStatus,
    wifi_scanned_once: &mut bool,
    steam_skin: bool,
    steam_launcher: bool,
    demo: bool,
    exiting: bool,
    ctx: &egui::Context,
) {
    let hide_host = demo || exiting;
    if !*wifi_scanned_once && !hide_host {
        *wifi_scanned_once = true;
        system.scan_wifi(ctx);
    }
    if hide_host {
        return;
    }
    system.refresh_network_details(ctx);
    if steam_launcher {
        system.refresh_ethernet_details(ctx);
    } else if !steam_skin
        && !status.wifi_snapshot_unsettled()
        && status.visible_wifi_link() == default_network_details::Wifi::Connected
    {
        // Only the Aurora Default Internet root consumes default-route gateway
        // reconciliation on the root page; request the existing passive bounded
        // readback without requiring Steam Network details to be opened.
        system.refresh_default_route_details(ctx);
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn project_internet_root_wifi(
    status: &crate::bigpicture::system::SystemStatus,
    hide_host: bool,
) -> (default_network_details::RootWifiReadout<'_>, Option<&net_diag::ScopedWifiReadback>) {
    let unsettled = hide_host || status.wifi_snapshot_unsettled();
    let link = if hide_host {
        default_network_details::Wifi::Unknown
    } else {
        status.visible_wifi_link()
    };
    let (mut projection, readback) = scoped_default_network(link, unsettled, status.controls.scoped_wifi_readback());
    if !hide_host {
        projection.settle_default_interfaces(status.controls.default_route_details());
    }
    (projection, readback)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_reachability_title() -> String {
    format!("{} · {}", t!("Wi-Fi"), t!("Internet"))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wifi_reachability_row(reachability: net_diag::WifiReachability) -> Row {
    Row::Info {
        label: wifi_reachability_title(),
        value: default_network_details::wifi_reachability_label(reachability).into(),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn internet_http_proxy_label(lang: i18n::Lang) -> String {
    let fallback = match lang {
        i18n::Lang::English => "HTTP Proxy",
        i18n::Lang::SimplifiedChinese => "HTTP 代理",
        i18n::Lang::Russian => "HTTP-прокси",
        i18n::Lang::French => "Proxy HTTP",
        i18n::Lang::Spanish => "Proxy HTTP",
    };
    i18n::steam_loc_for_lang(lang, "#Settings_Internet_HTTPProxy", fallback)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn internet_advanced_proxy_row(proxy_mode: net_diag::HttpProxyState) -> Row {
    Row::Info {
        label: internet_http_proxy_label(i18n::language()),
        value: default_network_details::scoped_proxy_mode_label(proxy_mode).into(),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn ethernet_root_rows(ethernet: &net_diag::EthernetReadback) -> Vec<Row> {
    let mut rows = vec![Row::Info {
        label: t!("Ethernet").into(),
        value: network_details::ethernet_status(ethernet.status).into(),
    }];
    if network_details::ethernet_has_link(ethernet.status) {
        rows.push(Row::Info {
            label: format!("{} · {}", t!("Ethernet"), t!("Internet")),
            value: network_details::ethernet_internet_status(ethernet).into(),
        });
    }
    rows
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn scoped_wifi_status(link: default_network_details::Wifi, ssid: Option<&str>, signal: Option<u8>) -> String {
    use default_network_details::Wifi;
    match link {
        Wifi::Connected => match (ssid, signal.filter(|s| *s <= 100)) {
            (Some(ssid), Some(signal)) => format!("{} · {ssid} ({signal}%)", t!("Connected")),
            (Some(ssid), None) => format!("{} · {ssid}", t!("Connected")),
            // A strength alone is not useful evidence of a specifically named network.
            (None, _) => t!("Connected").into(),
        },
        Wifi::Disconnected => t!("Disconnected").into(),
        Wifi::Connecting => t!("Connecting…").into(),
        Wifi::Blocked => t!("Off").into(),
        Wifi::Unavailable => t!("Adapter unavailable").into(),
        Wifi::Unknown => t!("Unknown").into(),
    }
}

pub(super) fn cached_network_clock_status(bp: &BigPicture) -> Option<&'static str> {
    cached_network_clock_status_at(
        bp,
        current_wake_epoch(),
        Instant::now(),
        net_diag::current_unix_secs(),
        unified_clock_witness(),
    )
}

fn cached_network_clock_status_at(
    bp: &BigPicture,
    epoch: u64,
    now: Instant,
    wall: Option<u64>,
    live_shared: Option<clock_recovery::ClockReadbackWitness>,
) -> Option<&'static str> {
    use clock_recovery::ClockRecoveryStatus as Status;
    let source = &bp.settings.clock_readback;
    if !source.fresh_at(epoch, now, wall) { return None; }
    // Details is cache-only. Never revive a shared value invalidated since the last root view.
    if let Some(shared) = live_shared.filter(|w| source.accepts_shared(now, w)) {
        return Some(ntp_readback_label(Some(shared.value.0)));
    }
    if source.shared.is_some() { return None; }
    if let Some((sync, _)) = source.local_fresh_at(now) {
        return Some(ntp_readback_label(Some(*sync)));
    }
    let (at, probe) = bp.settings.clock_probe.as_ref()?;
    if !now.checked_duration_since(*at)
        .is_some_and(|age| age < clock_recovery::CLOCK_READBACK_MAX_AGE)
    {
        return None;
    }
    Some(match probe.status {
        Status::Synced => match probe.timedatectl.as_ref().and_then(|sample| sample.ntp_synchronized) {
            Some(true) => t!("NTP synced"),
            Some(false) => t!("NTP unsynced"),
            None => t!("NTP unknown"),
        },
        Status::ColdBootEpochDetected { .. } => t!("Cold-boot epoch detected"),
        Status::SkewDetectedViaHttpDate { .. } | Status::TlsErrorSuspectsClockSkew =>
            t!("Clock skew detected"),
        Status::SyncInProgress => t!("Waiting for NTP sync"),
    })
}

pub(super) fn draw_cached_network_details(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32,
    snapshot: &network_details::CachedNetwork<'_>,
) {
    draw_cached_network_details_with_ipv6(bp, ui, view, pad, scale, snapshot, None, None, None, false, 0.0);
}

fn draw_cached_network_details_with_ipv6(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32,
    snapshot: &network_details::CachedNetwork<'_>, ipv6: Option<network_details::CachedIpv6>,
    ethernet: Option<&crate::bigpicture::system::net_diag::EthernetReadback>,
    route_readouts: Option<(Option<u64>, Option<net_diag::WifiLinkRates>, network_details::DefaultRouteDetails<String>)>,
    no_wifi_dns_reported: bool, stick_scroll: f32,
) {
    let s = primitives::sanitize_scale(scale);
    let clip = view.intersect(ui.clip_rect());
    if !clip.is_positive() {
        bp.settings.network_details.retire_scroll_body();
        return;
    }
    let title = t!("Network details");
    let left = clip.left() + pad;
    let top = clip.top() + 8.0 * s;
    ui.painter().text(pos2(left, top), Align2::LEFT_TOP, title, w::font_bold(38.0 * s),
        steam_skin_settings::COLOR_TEXT_PRIMARY);
    let body = Rect::from_min_max(
        pos2(left, (top + 68.0 * s).min(clip.bottom())),
        pos2((clip.right() - pad).max(left), (clip.bottom() - 6.0 * s).max(top + 68.0 * s)),
    ).intersect(clip);
    if !body.is_positive() {
        bp.settings.network_details.retire_scroll_body();
        return;
    }
    let owns_body = ui.is_enabled() && network_details_open(bp);
    let manual = bp.settings.network_details.scroll_body(ui, body, owns_body, stick_scroll);
    let active = manual.interactive;
    // Global route evidence is independent of the selected Wi-Fi readout.
    let (wifi_rate_kbps, wifi_directional_rates) = route_readouts.as_ref()
        .map(|(legacy, directions, _)| (*legacy, *directions)).unwrap_or_default();
    let default_routes = route_readouts.as_ref()
        .map(|(_, _, routes)| routes.each_ref().map(|(interface, absent)| (interface.as_deref(), *absent)));
    let layout = network_details::prepare_network_details(
        ui, body, body.x_range(), s, snapshot, ipv6, ethernet, wifi_rate_kbps,
        wifi_directional_rates, default_routes, no_wifi_dns_reported,
    );
    let (pos, rebased) = {
        let scroller = bp.scroller("network-details");
        let previous = scroller.pos;
        if active {
            scroller.clamp(layout.content_height, body.height());
        }
        (scroller.pos, active && scroller.pos != previous)
    };
    if rebased {
        bp.settings.network_details.retire_rebased_scroll_contact(ui);
    }
    if active && (manual.block_actions || rebased) {
        // The former row positions cannot lend this frame a captured action.
        // Still register the new hit rectangles for the next independent down.
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    bp.preferred = Some(network_details::back_id());
    let origin = body.top() - pos;
    let body_result = network_details::draw_prepared_network_details(
        ui, &mut bp.focus, origin, active, Place::Page, &layout, ipv6.is_some(),
        ethernet, default_routes.is_some(), manual.manual || rebased,
    );
    if body_result.action == Some(network_details::DetailsAction::Back) {
        if close_network_details(bp) {
            ui.ctx().request_repaint();
        }
        return;
    }
    if !active {
        return;
    }
    let reveal = bp.focus.moved.then(|| bp.focus.focused()).flatten()
        .map(|(rect, _)| (rect.top() - origin, rect.bottom() - origin));
    let scroller = bp.scroller("network-details");
    // A manual sample taken at the retired pose must not rebound the page.
    if !rebased {
        if let Some(drag) = manual.drag {
            // A direct gesture uses the actual displayed pose, not a pending
            // smooth target. Retire any older automatic reveal attraction.
            scroller.pos -= drag;
            scroller.target = scroller.pos;
            ui.ctx().request_repaint();
        } else if manual.manual {
            scroller.target += manual.delta;
        } else if let Some(offset) = body_result.readout_scroll {
            // Paging a tall readout never changes focus, routes, or the B action.
            scroller.target = offset;
        } else if let Some((start, end)) = reveal {
            scroller.reveal(start, end, body.height(), 16.0 * s);
        }
    }
    scroller.clamp(layout.content_height, body.height());
    scroller.step(ui);
    if rebased || scroller.pos != pos {
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
#[test]
fn w53_m43r_network_shrink_paints_and_registers_tail_before_next_input() {
    use egui::{Pos2, Shape, vec2};
    use network_details::{CachedAddresses, CachedNetwork, Link};

    let view = Rect::from_min_size(Pos2::ZERO, vec2(350.0, 400.0));
    let clock_id = Id::unique(("bp-settings-network-details", "clock"));
    let long_dns = (1..=8)
        .map(|i| format!("2001:db8:abcd:ffff:eeee:dddd:cccc:{i:x}"))
        .collect::<Vec<_>>();
    let short_dns = ["192.0.2.53".to_owned()];
    fn snapshot(dns: &[String]) -> CachedNetwork<'_> {
        CachedNetwork {
            link: Link::Connected,
            status_label: None,
            observed_ssid: Some("M43R-Synthetic-Network"),
            cache_active_ssid: Some("M43R-Synthetic-Network"),
            cache_unsettled: false,
            address_receipt_current: true,
            addresses: Some(CachedAddresses { ipv4: "192.0.2.27/24", gateway: "192.0.2.1", dns }),
            clock_status: Some("M43R clock tail"),
        }
    }
    let (long, short) = (snapshot(&long_dns), snapshot(&short_dns));
    for scale in [1.0_f32, 1.42, 1.5] {
        let ctx = egui::Context::default();
        ::ui::install_fonts(&ctx);
        super::paint::set_reduced_motion_ctx(&ctx, true);
        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = INTERNET;
        bp.scroller("rows").pos = 24.0;
        bp.scroller("rows").target = 38.0;
        assert!(enter_network_details(&mut bp));
        let mut frame = |bp: &mut BigPicture, snapshot: &CachedNetwork<'_>, stick,
                         press| {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, press);
                apply_network_transition_focus(bp);
                draw_cached_network_details_with_ipv6(
                    bp, ui, view, 12.0, scale, snapshot, None, None, None, false, stick,
                );
            });
            textures.finish(&mut out);
            let shown = out.shapes.iter().find_map(|item| match &item.shape {
                Shape::Text(text) if text.galley.job.text == "M43R clock tail" => {
                    let glyphs = text.galley.rect.translate(text.pos.to_vec2());
                    item.clip_rect.contains_rect(glyphs).then_some(item.clip_rect)
                }
                _ => None,
            });
            (shown, crate::test_textures::last_pass_widget(&ctx, clock_id))
        };

        frame(&mut bp, &long, 0.0, false);
        frame(&mut bp, &long, 10_000.0, false);
        assert!(frame(&mut bp, &long, 0.0, false).0.is_some());
        let old = bp.scroller("network-details").pos;

        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 100);
        let (painted, hit) = frame(&mut bp, &short, 0.0, true);
        let settled = bp.scroller("network-details").pos;
        assert!(settled > 60.0 && old > settled + 40.0, "{scale}: {old} -> {settled}");
        let shown = painted.expect("first shortened frame paints the full current tail");
        let hit = hit.expect("the current tail is registered in that same frame");
        assert_eq!(hit.interact_rect, shown);
        assert!(network_details_open(&bp));

        // A fresh controller scroll must take effect, and two fresh
        // confirms reveal Back and then activate it, not use a retired hit.
        frame(&mut bp, &short, -48.0, false);
        assert_eq!(bp.scroller("network-details").pos, settled - 48.0);
        bp.focus.current = Some(network_details::back_id());
        frame(&mut bp, &short, 0.0, true);
        assert!(network_details_open(&bp));
        assert_eq!(bp.scroller("network-details").pos, 0.0);
        frame(&mut bp, &short, 0.0, true);
        assert!(!network_details_open(&bp));
        apply_network_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(network_details::entry_id()));
        let parent = bp.scroller("rows");
        assert_eq!((parent.pos, parent.target), (24.0, 38.0));
    }
}

pub(super) fn draw_network_details_page(bp: &mut BigPicture, ui: &Ui, f: &Frame) {
    let clock = cached_network_clock_status(bp);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if ui.is_enabled() && !f.app.demo && !f.app.exiting {
            bp.system.refresh_network_details_for_visit(ui.ctx(), bp.settings.network_details.opened_at());
            bp.system.refresh_ethernet_details_for_visit(ui.ctx(), bp.settings.network_details.opened_at());
            bp.system.refresh_default_route_details(ui.ctx());
        }
        draw_live_network_details_from_cache(bp, ui, f.view, f.pad, f.s, f.app.demo || f.app.exiting, clock, f.stick_scroll);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    draw_cached_network_details_with_ipv6(bp, ui, f.view, f.pad, f.s, &network_details::CachedNetwork {
        link: network_details::Link::Unknown,
        status_label: None,
        observed_ssid: None,
        cache_active_ssid: None,
        cache_unsettled: true,
        address_receipt_current: false,
        addresses: None,
        clock_status: clock,
    }, None, None, None, false, f.stick_scroll);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct ProjectedNetworkDetails {
    connected: bool,
    status: String,
    observed_ssid: Option<String>,
    ipv4: String,
    gateway: String,
    dns: Vec<String>,
    unsettled: bool,
    receipt_current: bool,
    no_dns_reported: bool,
    ipv6_address: Option<(std::net::Ipv6Addr, u8)>,
    ipv6_gateway: Option<std::net::Ipv6Addr>,
    ipv6_device: Option<String>,
    route_readouts: Option<(Option<u64>, Option<net_diag::WifiLinkRates>, network_details::DefaultRouteDetails<String>)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn project_scoped_network_details(
    link: default_network_details::Wifi,
    unsettled: bool,
    readback: Option<&net_diag::ScopedWifiReadback>,
    wifi_read_pending: bool,
    default_routes: Option<network_details::DefaultRouteDetails<String>>,
) -> ProjectedNetworkDetails {
    let (projection, readback) = scoped_default_network(link, unsettled, readback);
    let connected = projection.link == default_network_details::Wifi::Connected;
    let signal = readback.and_then(|group| group.ap.as_ref()).and_then(|ap| ap.signal);
    let status = if wifi_read_pending {
        t!("Wi-Fi operation pending").to_owned()
    } else {
        scoped_wifi_status(projection.link, projection.ssid, signal)
    };
    let status = if let Some(receipt) = readback {
        let proxy = default_network_details::scoped_proxy_mode_label(receipt.network.proxy);
        format!("{status} · {}: {proxy}", t!("Configured proxy"))
    } else { status };
    let status = format!("{status} · {}: {}", wifi_reachability_title(),
        default_network_details::wifi_reachability_label(projection.reachability));
    // Own the projected fields before the painter mutably takes BigPicture.
    let observed_ssid = projection.ssid.map(str::to_owned);
    let ipv4 = projection.ipv4.unwrap_or_default().to_owned();
    let gateway = projection.gateway.unwrap_or_default().to_owned();
    let no_dns_reported = projection.no_dns_reported;
    let dns = projection.dns.into_iter().map(str::to_owned).collect();
    let receipt_current = connected && readback.is_some();
    let (ipv6_address, ipv6_gateway, ipv6_device) = readback
        .map(|receipt| (receipt.ipv6.address, receipt.ipv6.gateway, Some(receipt.network.detail.device.clone())))
        .unwrap_or((None, None, None));
    let wifi_rate_kbps = readback.and_then(|group| group.link_rate_kbps);
    let wifi_directional_rates = readback.and_then(|group| group.network.detail.directional_link_rates);
    let route_readouts = default_routes.map(|routes| (wifi_rate_kbps, wifi_directional_rates, routes));
    ProjectedNetworkDetails {
        connected,
        status,
        observed_ssid,
        ipv4,
        gateway,
        dns,
        unsettled,
        receipt_current,
        no_dns_reported,
        ipv6_address,
        ipv6_gateway,
        ipv6_device,
        route_readouts,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
fn draw_projected_network_details(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32,
    projected: &ProjectedNetworkDetails,
    ethernet: Option<&net_diag::EthernetReadback>,
    clock: Option<&str>, stick_scroll: f32,
) {
    let ipv6 = network_details::CachedIpv6 {
        address: projected.ipv6_address,
        gateway: projected.ipv6_gateway,
        device: projected.ipv6_device.as_deref(),
    };
    let snapshot = network_details::CachedNetwork {
        link: if projected.connected { network_details::Link::Connected } else { network_details::Link::Unknown },
        status_label: Some(&projected.status),
        observed_ssid: projected.observed_ssid.as_deref(),
        // Both the displayed SSID and the scoped readback must be current,
        // never human-readable NetworkManager profile aliases.
        cache_active_ssid: projected.observed_ssid.as_deref().filter(|_| projected.receipt_current),
        cache_unsettled: projected.unsettled,
        address_receipt_current: projected.receipt_current,
        addresses: projected.receipt_current.then_some(network_details::CachedAddresses {
            ipv4: &projected.ipv4,
            gateway: &projected.gateway,
            dns: &projected.dns,
        }),
        clock_status: clock,
    };
    draw_cached_network_details_with_ipv6(bp, ui, view, pad, scale, &snapshot,
        Some(ipv6), ethernet, projected.route_readouts.clone(), projected.no_dns_reported, stick_scroll);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn draw_live_network_details_from_cache(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32,
    hide_host: bool, clock: Option<&str>, stick_scroll: f32,
) {
    let unsettled = hide_host || bp.sys_status.wifi_snapshot_unsettled();
    let link = if hide_host { default_network_details::Wifi::Unknown }
        else { bp.sys_status.visible_wifi_link() };
    let control = &bp.sys_status.controls;
    let readback = bp.settings.network_details.opened_at()
        .and_then(|opened| control.scoped_wifi_readback_after(opened));
    let wifi_read_pending = !hide_host && control.wifi_read_pending();
    let ethernet = if !hide_host {
        control.ethernet_readback().cloned().map(|mut group| {
            // Link status is a separate passive witness. Never attach the old
            // adapter's addresses, link speed or reachability to this visit.
            if bp.settings.network_details.opened_at().and_then(|opened| control.ethernet_readback_after(opened)).is_none() {
                group.routes = None;
            }
            group
        })
    } else {
        None
    };
    let default_routes = (!hide_host).then(||
        control.default_route_details().map(|(interface, absent)| (interface.map(str::to_owned), absent)));
    let projected = project_scoped_network_details(
        link, unsettled, readback, wifi_read_pending, default_routes,
    );
    draw_projected_network_details(bp, ui, view, pad, scale, &projected, ethernet.as_ref(), clock, stick_scroll);
}

#[cfg(test)]
mod w41_network_settings_tests {
    use super::*;
    use default_network_details::Wifi;

    // The Internet row is a read-only navigation action. Paint and admit its
    // actual projected row, without building the live Internet inventory or
    // starting a monitor. In particular, a returned parent first gets its
    // neutral paint before any independent A may open a second visit.
    fn open_projected_details_fixture(bp: &mut BigPicture, ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures) {
        let rows = settings_rows_for_skin(bp, Vec::new(), true);
        let Some(Row::Button { key, act: Act::EnterNetworkDetails, .. }) = rows.first() else {
            panic!("missing actual Internet details entry");
        };
        assert_eq!(key, network_details::ENTRY_KEY);
        assert!(network_details_root(bp) && !network_details_open(bp));
        let visit = network_details_visit(bp);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1080.0, 1770.0));
        let row = Rect::from_min_size(pos2(220.0, 100.0), vec2(380.0, 64.0));
        let entry = network_details::entry_id();
        bp.focus.current = Some(entry);
        bp.focus.by_pointer = false;
        let mut unexpected = false;
        let mut prime = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            apply_network_transition_focus(bp);
            unexpected |= bp.focus.item(ui, entry, row, screen, Place::Bar).activated;
        });
        textures.finish(&mut prime);
        assert!(!unexpected && !network_details_open(bp));
        assert_eq!(bp.focus.current, Some(entry));
        let mut opens = 0;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            if !network_details_open(bp)
                && bp.focus.item(ui, entry, row, screen, Place::Bar).activated
            {
                assert!(enter_network_details(bp));
                opens += 1;
            }
        });
        textures.finish(&mut output);
        assert_eq!(opens, 1, "one real root confirmation must open exactly one visit");
        assert!(network_details_open(bp));
        assert_eq!(network_details_visit(bp), visit);
        assert!(bp.settings.network_details.opened_at().is_some());
    }

    fn details_frame_with(
        bp: &mut BigPicture, ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures, covered: bool,
        draw: impl FnMut(&mut BigPicture, &Ui, Rect),
    ) -> Vec<String> {
        details_frame_with_size(bp, ctx, textures, covered, vec2(1080.0, 1770.0), draw)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn live_details_frame_size(bp: &mut BigPicture, ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures, covered: bool, size: egui::Vec2) -> Vec<String> {
        details_frame_with_size(bp, ctx, textures, covered, size, |bp, ui, screen| {
            draw_live_network_details_from_cache(bp, ui, screen, 12.0, 1.0, false, None, 0.0);
        })
    }

    fn details_frame_with_size(bp: &mut BigPicture, ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures, covered: bool, size: egui::Vec2,
        mut draw: impl FnMut(&mut BigPicture, &Ui, Rect)) -> Vec<String> {
        fn collect(shape: &egui::Shape, text: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(item) => text.push(item.galley.job.text.clone()),
                egui::Shape::Vec(items) => items.iter().for_each(|item| collect(item, text)),
                _ => {}
            }
        }
        let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
        let visit = network_details_visit(bp);
        let opened = bp.settings.network_details.opened_at();
        assert!(network_details_open(bp) && opened.is_some());
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            if covered { ui.disable(); }
            if !covered {
                // This helper paints a cache receipt, not a fresh A. A true
                // press here would activate the real selected Back row and
                // close the visit even on a successful read-only projection.
                bp.focus.begin(ui, None, false);
                apply_network_transition_focus(bp);
            }
            assert!(network_details_open(bp));
            draw(bp, &*ui, screen);
        });
        textures.finish(&mut output);
        assert!(network_details_open(bp), "passive receipt paint must not navigate");
        assert_eq!(network_details_visit(bp), visit);
        assert_eq!(bp.settings.network_details.opened_at(), opened);
        let mut text = Vec::new();
        output.shapes.iter().for_each(|shape| collect(&shape.shape, &mut text));
        text
    }

    #[allow(clippy::too_many_arguments)]
    fn projected_details_frame(
        bp: &mut BigPicture, ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures, covered: bool,
        link: Wifi, unsettled: bool,
        readback: Option<&net_diag::ScopedWifiReadback>,
        ethernet: Option<&net_diag::EthernetReadback>,
    ) -> Vec<String> {
        let projected = project_scoped_network_details(
            link, unsettled, readback, false, Some([(None, false), (None, false)]),
        );
        details_frame_with(bp, ctx, textures, covered, |bp, ui, screen| {
            draw_projected_network_details(bp, ui, screen, 12.0, 1.0, &projected, ethernet, None, 0.0);
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn live_details_frame(
        bp: &mut BigPicture, ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures, covered: bool,
    ) -> Vec<String> {
        details_frame_with(bp, ctx, textures, covered, |bp, ui, screen| {
            draw_live_network_details_from_cache(bp, ui, screen, 12.0, 1.0, false, None, 0.0);
        })
    }

    fn manual_leaf_frame(
        bp: &mut BigPicture, ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        screen: Rect, events: Vec<egui::Event>, covered: bool, press: bool,
        moved: bool, stick: f32, projected: &ProjectedNetworkDetails,
    ) -> Vec<egui::epaint::ClippedShape> {
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), events, ..Default::default()
        }, |ui| {
            if covered { ui.disable(); }
            if !covered {
                bp.focus.begin(ui, None, press);
                apply_network_transition_focus(bp);
                if moved { bp.focus.moved = true; }
            }
            draw_projected_network_details(bp, ui, screen, 12.0, 1.0, projected, None, None, stick);
        });
        textures.finish(&mut output);
        output.shapes
    }

    fn manual_leaf_fixture() -> ProjectedNetworkDetails {
        let mut sample = net_diag::bracketed_wifi_dns_fixture("", "", 2).unwrap();
        sample.network.detail.dns = (1..=8)
            .map(|i| format!("2001:db8:abcd:ffff:eeee:dddd:cccc:{i:x}")).collect();
        let mut result = project_scoped_network_details(
            Wifi::Connected, false, Some(&sample), false, None);
        result.ipv6_address = Some(("2001:db8:1234:ab00:abcd:ef01:2345:6789".parse().unwrap(), 64));
        result.ipv6_gateway = Some("2001:db8:1234:ab00::1".parse().unwrap());
        result
    }

    fn manual_leaf_paints_dns_tail(shapes: &[egui::epaint::ClippedShape], value: &str) -> bool {
        shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == value => {
                let bottom = text.pos.y + text.galley.rect.bottom();
                !text.galley.elided && bottom > shape.clip_rect.top()
                    && bottom <= shape.clip_rect.bottom() + 0.5
            }
            _ => false,
        })
    }

    #[test]
    fn w53_network_details_manual_scroll_keeps_owner_and_readout_tail() {
        use egui::{Event, Modifiers, PointerButton, pos2};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || for pct in [100_u8, 150] {
                for touch in [false, true] {
                    let ctx = egui::Context::default();
                    ::ui::install_fonts(&ctx);
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut bp = BigPicture::default();
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0, 360.0));
                    let projected = manual_leaf_fixture();
                    let value = projected.dns.join(", ");
                    let id = Id::unique(("bp-settings-network-details", "dns"));
                    bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                    bp.open(Page::Settings, 1.0);
                    bp.settings.section = INTERNET;
                    bp.scroller("rows").pos = 24.0;
                    bp.scroller("rows").target = 38.0;
                    assert!(enter_network_details(&mut bp));
                    manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![], false, false,
                        false, 0.0, &projected);
                    bp.focus.current = Some(id);
                    let start = pos2(160.0, 300.0);
                    let end = pos2(160.0, 125.0);
                    let edge = |pos, pressed| Event::PointerButton {
                        pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                    };
                    let mut seen_tail = false;
                    for _ in 0..100 {
                        if touch {
                            manual_leaf_frame(&mut bp, &ctx, &mut textures, screen,
                                vec![Event::PointerMoved(start), edge(start, true)], false, false,
                                false, 0.0, &projected);
                            let moved_frame = manual_leaf_frame(&mut bp, &ctx, &mut textures, screen,
                                vec![Event::PointerMoved(end)], false, false, true, 0.0, &projected);
                            seen_tail |= manual_leaf_paints_dns_tail(&moved_frame, &value);
                            let release_frame = manual_leaf_frame(&mut bp, &ctx, &mut textures, screen,
                                vec![edge(end, false)], false, true, false, 0.0, &projected);
                            seen_tail |= manual_leaf_paints_dns_tail(&release_frame, &value);
                        } else {
                            let before = bp.scroller("network-details").target;
                            let shapes = manual_leaf_frame(&mut bp, &ctx, &mut textures, screen,
                                vec![], false, false, true, 55.0, &projected);
                            let after = bp.scroller("network-details").target;
                            assert!(after >= before && after <= before + 55.01);
                            seen_tail |= manual_leaf_paints_dns_tail(&shapes, &value);
                        }
                        assert!(network_details_open(&bp));
                        assert_eq!(bp.focus.current, Some(id));
                        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (24.0, 38.0));
                        if seen_tail { break; }
                    }
                    assert!(seen_tail, "manual scroll must paint the unelided DNS tail; {lang:?}/{pct}/touch={touch}");
                    assert!(bp.scroller("network-details").pos > 0.0);
                    assert!(close_network_details(&mut bp));
                    assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (24.0, 38.0));
                }
            });
        }
    }

    #[test]
    fn w53_network_details_manual_scroll_retires_covered_outside_and_old_visit_contacts() {
        use egui::{Event, Modifiers, PointerButton, pos2};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0, 360.0));
        let projection = manual_leaf_fixture();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = INTERNET;
        bp.scroller("rows").pos = 24.0;
        bp.scroller("rows").target = 38.0;
        assert!(enter_network_details(&mut bp));
        let back = network_details::back_id();
        let start = pos2(160.0, 290.0);
        let outside = pos2(160.0, 30.0);
        let edge = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![], false, false, false, 0.0, &projection);
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![Event::PointerMoved(start), edge(start, true)],
            false, false, false, 0.0, &projection);
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![Event::PointerMoved(outside)],
            false, true, false, 50.0, &projection);
        assert!(network_details_open(&bp));
        assert_eq!(bp.scroller("network-details").target, 0.0);
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![Event::PointerMoved(start)],
            true, true, false, 50.0, &projection);
        assert_eq!(bp.scroller("network-details").target, 0.0);
        // Old pointer contact remains down through cover and re-entry.
        assert!(close_network_details(&mut bp));
        assert!(enter_network_details(&mut bp));
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![edge(start, false)],
            false, true, false, 90.0, &projection);
        assert!(network_details_open(&bp));
        assert_eq!(bp.focus.current, Some(back));
        assert_eq!(bp.scroller("network-details").target, 0.0);
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (24.0, 38.0));
        // Fresh explicit A still returns, and restores the original root pose.
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![], false, true, false, 0.0, &projection);
        assert!(!network_details_open(&bp));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (24.0, 38.0));
    }

    #[test]
    fn w53_network_details_manual_scroll_beats_cache_reflow_and_keeps_focus() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0, 360.0));
        let fresh = manual_leaf_fixture();
        let stale = project_scoped_network_details(Wifi::Unknown, true, None, false, None);
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = INTERNET;
        bp.scroller("rows").pos = 24.0;
        bp.scroller("rows").target = 38.0;
        assert!(enter_network_details(&mut bp));
        let dns = Id::unique(("bp-settings-network-details", "dns"));
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![], false, false, false, 0.0, &stale);
        bp.focus.current = Some(dns);
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![], false, false, false, 0.0, &stale);
        let before = bp.scroller("network-details").target;
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![], false, true, true, 55.0, &fresh);
        let after = bp.scroller("network-details").target;
        assert_eq!(after, before + 55.0, "fresh long readout reveal must not override the manual delta");
        assert_eq!(bp.focus.current, Some(dns));
        assert!(network_details_open(&bp));
        manual_leaf_frame(&mut bp, &ctx, &mut textures, screen, vec![], false, true, true, -35.0, &stale);
        assert!(bp.scroller("network-details").target <= after);
        assert_eq!(bp.focus.current, Some(dns));
        assert!(network_details_open(&bp));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (24.0, 38.0));
    }

    // Exercise the exact worker-to-visit boundary without constructing an
    // Odin SystemMonitor. Late delivery does not change the observation time.
    #[test]
    fn w53_wifi_details_portable_visit_filters_stale_equal_and_missing_receipts() {
        use net_diag::ScopedWifiReadback;
        let observed = Instant::now();
        let step = Duration::from_millis(1);
        let mut sample = net_diag::bracketed_wifi_dns_fixture("", "", 2).unwrap();
        sample.network.detail.dns = vec!["192.0.2.53".into()];
        let receipt = (sample, observed + step);
        let project = |opened| project_scoped_network_details(
            Wifi::Connected, false, ScopedWifiReadback::for_visit(Some(&receipt), opened), false, None,
        );
        let fresh = project(observed);
        assert!(fresh.receipt_current);
        assert_eq!(fresh.ipv4, "192.0.2.27/24");
        assert!(!fresh.dns.is_empty());
        for opened in [observed + step, observed + step * 2] {
            let stale = project(opened);
            assert!(stale.connected && !stale.receipt_current);
            assert!(stale.ipv4.is_empty() && stale.dns.is_empty() && stale.observed_ssid.is_none());
            assert!(ScopedWifiReadback::for_visit(None, opened).is_none());
        }
        assert_eq!(receipt.0.network.detail.ip4_address, "192.0.2.27/24");
    }

    #[test]
    fn w53_wifi_details_reentry_renders_visit_states_and_focus_return() {
        use net_diag::WifiReachability::{Full, NoInternet, Portal};
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || for pct in [100_u8, 150] {
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.open(Page::Settings, 1.0);
                bp.settings.section = INTERNET;
                open_projected_details_fixture(&mut bp, &ctx, &mut textures);
                let opened = bp.settings.network_details.opened_at().unwrap();

                let mut a = net_diag::bracketed_wifi_dns_fixture("", "", 2).unwrap();
                assert_eq!(a.reachability, Portal);
                a.network.detail.dns = vec!["192.0.2.53".to_owned()];
                let wired = net_diag::EthernetReadback {
                    status: net_diag::EthernetStatus::Connected,
                    routes: Some(net_diag::EthernetRoutes {
                        ipv4: "203.0.113.22/24".into(),
                        ..Default::default()
                    }),
                };
                let a_frame = projected_details_frame(
                    &mut bp, &ctx, &mut textures, false, Wifi::Connected, false, Some(&a), Some(&wired),
                ).join("\n");
                assert!(a_frame.contains("192.0.2.53"));
                assert!(a_frame.contains("192.0.2.27/24"));
                assert!(a_frame.contains(default_network_details::wifi_reachability_label(Portal)));
                assert!(a_frame.contains("203.0.113.22/24"));

                assert!(close_network_details(&mut bp));
                assert!(!network_details_open(&bp));
                assert!(bp.settings.network_details.opened_at().is_none());
                assert!(matches!(bp.settings.network_transition_focus, Some((id, _))
                    if id == network_details::entry_id()));

                open_projected_details_fixture(&mut bp, &ctx, &mut textures);
                let reopened = bp.settings.network_details.opened_at().unwrap();
                assert!(reopened >= opened);
                let early = projected_details_frame(
                    &mut bp, &ctx, &mut textures, false, Wifi::Connected, false, None, Some(&wired),
                ).join("\n");
                assert!(!early.contains("192.0.2.53") && !early.contains("192.0.2.27/24"));
                assert!(!early.contains(default_network_details::wifi_reachability_label(Portal)));
                assert!(early.contains(t!("Connected")) && early.contains("203.0.113.22/24"));

                let unsettled = projected_details_frame(
                    &mut bp, &ctx, &mut textures, false, Wifi::Connected, true, Some(&a), Some(&wired),
                ).join("\n");
                assert!(!unsettled.contains("192.0.2.53") && !unsettled.contains("192.0.2.27/24"));
                assert!(!unsettled.contains(default_network_details::wifi_reachability_label(Portal)));
                assert!(unsettled.contains("203.0.113.22/24"));

                let covered = projected_details_frame(
                    &mut bp, &ctx, &mut textures, true, Wifi::Connected, false, None, Some(&wired),
                ).join("\n");
                assert!(!covered.contains("192.0.2.53") && covered.contains("203.0.113.22/24"));

                let mut b = net_diag::bracketed_wifi_dns_fixture("", "", 1).unwrap();
                assert_eq!(b.reachability, NoInternet);
                b.network.detail.ip4_address = "198.51.100.41/24".into();
                for expected in [NoInternet, Full] {
                    b.reachability = expected;
                    let visible = projected_details_frame(
                        &mut bp, &ctx, &mut textures, false, Wifi::Connected, false, Some(&b), Some(&wired),
                    ).join("\n");
                    assert!(visible.contains("198.51.100.41/24"));
                    assert!(visible.contains(default_network_details::wifi_reachability_label(expected)));
                    assert!(!visible.contains("192.0.2.53"));
                }
                assert!(close_network_details(&mut bp));
                assert!(matches!(bp.settings.network_transition_focus, Some((id, _))
                    if id == network_details::entry_id()));
            });
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m30n_wired_details_reopen_retires_previsit_address_group() {
        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || for pct in [100_u8, 150] {
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.open(Page::Settings, 1.0);
                bp.settings.section = INTERNET;
                let monitor = crate::bigpicture::system::SystemMonitor::offline_test_monitor();
                let wired = |ip: &str, dns: &str, reachability| net_diag::EthernetReadback {
                    status: net_diag::EthernetStatus::Connected,
                    routes: Some(net_diag::EthernetRoutes { device: Some("eth0".into()),
                        ipv4: ip.into(), dns: vec![dns.into()], reachability, ..Default::default() }),
                };
                let a = wired("192.0.2.7/24", "192.0.2.53", net_diag::EthernetReachability::Full);
                let b = wired("198.51.100.8/24", "198.51.100.54", net_diag::EthernetReachability::NoInternet);
                let mut paint = |bp: &mut BigPicture, at| {
                    bp.sys_status = monitor.offline_cached_at(at);
                    live_details_frame_size(bp, &ctx, &mut textures, false, vec2(530.0, 2900.0)).join(" ")
                };
                assert!(enter_network_details(&mut bp));
                let first = bp.settings.network_details.opened_at().unwrap();
                let old = first + Duration::from_micros(1);
                assert_eq!(monitor.offline_ethernet_owners(Some(first),old,true),(true,false));
                monitor.complete_offline_ethernet(old,Some(a.clone()));
                assert!(paint(&mut bp,old).contains("192.0.2.7/24"));
                // A short second visit starts an A read; B reopens while that exact slot
                // is still occupied. No fake five-second wait or post-receipt resampling.
                assert!(close_network_details(&mut bp));
                assert!(enter_network_details(&mut bp));
                let last_a_visit = bp.settings.network_details.opened_at().unwrap();
                assert_eq!(monitor.offline_ethernet_owners(Some(last_a_visit),last_a_visit,true),(true,false));
                let late_a_sampled = Instant::now();
                assert!(close_network_details(&mut bp));
                assert!(enter_network_details(&mut bp));
                let opened = bp.settings.network_details.opened_at().unwrap();
                assert!(opened > old);
                assert_eq!(monitor.offline_ethernet_owners(Some(opened),opened,false),(true,false));
                assert!(!paint(&mut bp,opened).contains("192.0.2.7/24"));
                monitor.complete_offline_ethernet(late_a_sampled, Some(a));
                assert!(monitor.offline_cached_at(opened).controls.ethernet_readback().is_some());
                let waiting = paint(&mut bp,opened);
                assert!(!waiting.contains("192.0.2.7") && !waiting.contains("192.0.2.53"));
                assert_eq!(monitor.offline_ethernet_owners(Some(opened),opened,false),(false,true));
                assert_eq!(monitor.offline_ethernet_owners(Some(opened),opened,true),(true,false));
                let failed = opened + Duration::from_millis(1);
                monitor.complete_offline_ethernet(failed,None);
                assert_eq!(monitor.offline_ethernet_owners(Some(opened),failed,false),(false,false));
                assert!(monitor.offline_cached_at(failed).controls.ethernet_readback_after(opened).is_none());
                let retry = failed + Duration::from_secs(5);
                assert_eq!(monitor.offline_ethernet_owners(Some(opened),retry,true),(true,false));
                monitor.complete_offline_ethernet(retry,Some(b.clone()));
                let visible = paint(&mut bp,retry);
                assert!(visible.contains("198.51.100.8/24") && visible.contains("198.51.100.54"));
                assert_eq!(bp.sys_status.controls.ethernet_readback_after(opened),Some(&b));
                monitor.complete_offline_wifi_details(11,retry,retry,None,None);
                assert!(paint(&mut bp,retry).contains("198.51.100.8/24"));
                assert!(close_network_details(&mut bp));
                assert!(matches!(bp.settings.network_transition_focus,Some((id,_)) if id == network_details::entry_id()));
            });
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_network_details_visit_refresh_paints_only_post_open_samples() {
        use crate::bigpicture::system::SystemMonitor;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::French] {
            crate::builtin::with_language(lang, || for pct in [100_u8, 150] {
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.open(Page::Settings, 1.0);
                bp.settings.section = INTERNET;
                let mut monitor = SystemMonitor::offline_test_monitor();
                let mut old = net_diag::bracketed_wifi_dns_fixture("", "", 2).unwrap();
                old.network.detail.ip4_address = "192.0.2.79/24".into();
                old.network.detail.dns = vec!["192.0.2.53".into()];
                let started = Instant::now() - Duration::from_millis(5);
                monitor.seed_offline_network_details(Wifi::Connected, Some(old.clone()), None, started, 1);
                monitor.refresh_network_details(&ctx); // real root refresh, warm cache
                assert_eq!(monitor.queued_network_reads(), (false, false, false));
                assert!(enter_network_details(&mut bp));
                let opened = bp.settings.network_details.opened_at().unwrap();
                monitor.refresh_network_details_for_visit(&ctx, Some(opened));
                assert_eq!(monitor.queued_network_reads(), (false, true, false));
                let (active, queued, _) = monitor.offline_wifi_refresh_at(&ctx, Some(opened), opened, true);
                assert!(active && !queued);
                bp.sys_status = monitor.offline_cached_at(opened);
                let waiting = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                assert!(!waiting.contains("192.0.2.79") && !waiting.contains("192.0.2.53"));
                assert!(waiting.contains(t!("Unknown")));
                let sampled = Instant::now().max(opened + Duration::from_nanos(1));
                monitor.complete_queued_offline_wifi_details(sampled, sampled, Some(old.clone()));
                bp.sys_status = monitor.offline_cached_at(sampled);
                let visible = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                assert!(visible.contains("192.0.2.79/24") && visible.contains("192.0.2.53"));
                assert!(close_network_details(&mut bp));
                assert!(enter_network_details(&mut bp));
                let reopened = bp.settings.network_details.opened_at().unwrap();
                assert!(reopened >= sampled);
                // Fresh receipt in root cache, but stale for the second visit.
                monitor.refresh_network_details_for_visit(&ctx, Some(reopened));
                assert_eq!(monitor.queued_network_reads(), (false, true, false));
                let (active, queued, _) = monitor.offline_wifi_refresh_at(&ctx, Some(reopened), reopened, true);
                assert!(active && !queued);
                let (active, queued, _) = monitor.offline_wifi_refresh_at(&ctx, Some(reopened), reopened, false);
                assert!(active && !queued);
                bp.sys_status = monitor.offline_cached_at(reopened);
                let pending = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                assert!(!pending.contains("192.0.2.79") && !pending.contains("192.0.2.53"));
                let failed = reopened + Duration::from_millis(1);
                monitor.complete_queued_offline_wifi_details(failed, failed, None);
                bp.sys_status = monitor.offline_cached_at(failed);
                let no_receipt = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                assert!(!no_receipt.contains("192.0.2.79") && !no_receipt.contains("192.0.2.53"));
                assert!(no_receipt.contains(t!("Unknown")));
                assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), failed + Duration::from_secs(1), false),
                    (false, false, Duration::from_secs(3)));
                assert!(close_network_details(&mut bp));
            });
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_wifi_details_reentry_waits_for_post_open_observation() {
        use net_diag::WifiReachability::{Full, NoInternet, Portal};
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || for pct in [100_u8, 150] {
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.open(Page::Settings, 1.0);
                bp.settings.section = INTERNET;
                assert!(enter_network_details(&mut bp));

                let mut a = net_diag::bracketed_wifi_dns_fixture("", "", 2).unwrap();
                assert_eq!(a.reachability, Portal);
                a.network.detail.dns = vec!["192.0.2.53".to_owned()];
                let wired = net_diag::EthernetReadback {
                    status: net_diag::EthernetStatus::Connected,
                    routes: Some(net_diag::EthernetRoutes {
                        ipv4: "203.0.113.22/24".into(),
                        ..Default::default()
                    }),
                };
                let ms = Duration::from_millis(1);
                let opened = bp.settings.network_details.opened_at().unwrap();
                let first = opened + Duration::from_micros(1);
                let monitor = crate::bigpicture::system::SystemMonitor::offline_test_monitor();
                monitor.seed_offline_network_details(Wifi::Connected, None, None, opened, 0);
                monitor.complete_offline_wifi_details(1, first, first, Some(a.clone()), Some(wired.clone()));
                bp.sys_status = monitor.offline_cached_at(first);
                let a_frame = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                assert!(a_frame.contains("192.0.2.53"));
                assert!(a_frame.contains(default_network_details::wifi_reachability_label(Portal)));

                assert!(close_network_details(&mut bp));
                assert!(!network_details_open(&bp));
                let before_reopen = Instant::now();
                assert!(before_reopen > first);
                monitor.complete_offline_wifi_details(2, first + (before_reopen - first) / 2,
                    before_reopen, Some(a.clone()), None);
                assert!(enter_network_details(&mut bp));
                let reopened = bp.settings.network_details.opened_at().unwrap();
                bp.sys_status = monitor.offline_cached_at(reopened);
                assert!(bp.sys_status.controls.scoped_wifi_readback().is_some(),
                    "restriction is scoped to Details, not the shared root cache");
                let early = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                assert!(!early.contains("192.0.2.53") && !early.contains("192.0.2.27/24"));
                assert!(!early.contains(default_network_details::wifi_reachability_label(Portal)));
                assert!(early.contains(t!("Connected")) && !early.contains("203.0.113.22/24"));

                // The boundary itself does not order an observation after
                // open. Later delivery cannot turn equality into fresh data.
                monitor.complete_offline_wifi_details(3, reopened, reopened + ms, Some(a), None);
                bp.sys_status = monitor.offline_cached_at(reopened + ms);
                let covered = live_details_frame(&mut bp, &ctx, &mut textures, true).join("\n");
                assert!(!covered.contains("192.0.2.53"));
                assert!(!covered.contains("203.0.113.22/24"));
                let failed = reopened + ms * 2;
                monitor.complete_offline_wifi_details(4, failed, failed, None, Some(wired));
                bp.sys_status = monitor.offline_cached_at(failed);
                let failure = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                assert!(!failure.contains("192.0.2.53") && failure.contains("203.0.113.22/24"));
                assert_eq!(bp.sys_status.visible_wifi_link(), Wifi::Connected);

                let mut b = net_diag::bracketed_wifi_dns_fixture("", "", 1).unwrap();
                assert_eq!(b.reachability, NoInternet);
                b.network.detail.ip4_address = "198.51.100.41/24".into();
                for (next, expected) in [(5, NoInternet), (6, Full)] {
                    let at = failed + ms * next;
                    b.reachability = expected;
                    monitor.complete_offline_wifi_details(next as u64, at, at, Some(b.clone()), None);
                    bp.sys_status = monitor.offline_cached_at(at);
                    let visible = live_details_frame(&mut bp, &ctx, &mut textures, false).join("\n");
                    assert!(visible.contains("198.51.100.41/24"));
                    assert!(visible.contains(default_network_details::wifi_reachability_label(expected)));
                    assert!(!visible.contains("192.0.2.53"));
                }
                assert!(close_network_details(&mut bp));
                assert!(matches!(bp.settings.network_transition_focus, Some((id, _))
                    if id == network_details::entry_id()));
            });
        }
    }

    #[test]
    fn w53_wifi_dns_absent_is_not_lookup_failure_or_late_unknown() {
        use net_diag::WifiReachability::{NoInternet, Portal};
        let empty = net_diag::bracketed_wifi_dns_fixture("", "", 1).unwrap();
        let malformed_v4 = "IP4.DNS[1]:bad-v4\n";
        let broken = net_diag::bracketed_wifi_dns_fixture(malformed_v4, malformed_v4, 2).unwrap();
        let dual = "IP4.DNS[1]:bad-v4\nIP6.DNS[1]:2001:db8::53\n";
        let mixed = net_diag::bracketed_wifi_dns_fixture(dual, dual, 2).unwrap();
        let partial = "IP4.DNS[1]\n";
        let partial = net_diag::bracketed_wifi_dns_fixture(partial, partial, 2).unwrap();
        // A changing same-config lease must be discarded by the closing
        // readback; do not let it report empty, failure or the old resolver.
        let retired = net_diag::bracketed_wifi_dns_fixture("IP4.DNS[1]:192.0.2.53\n", "", 2);
        assert!(retired.is_none());
        assert_eq!(empty.reachability, NoInternet);
        assert_eq!(mixed.reachability, Portal);
        assert_eq!(mixed.network.detail.dns, ["2001:db8::53"]);
        let v6_only = "IP6.DNS[1]:2001:db8::53\n";
        assert_eq!(net_diag::bracketed_wifi_dns_fixture(v6_only, dual, 2)
            .expect("the same valid v6 resolver survives malformed v4").network.detail.dns, ["2001:db8::53"]);
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::French] {
            crate::builtin::with_language(lang, || for pct in [100_u8, 150] {
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.open(Page::Settings, 1.0);
                bp.settings.section = INTERNET;
                open_projected_details_fixture(&mut bp, &ctx, &mut textures);
                let opened = bp.settings.network_details.opened_at().unwrap();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let (monitor, start) = {
                    let monitor = crate::bigpicture::system::SystemMonitor::offline_test_monitor();
                    monitor.seed_offline_network_details(Wifi::Connected, None, None, opened, 0);
                    (monitor, opened + Duration::from_micros(1))
                };
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let _ = opened;
                for (i, (sample, expected, reachability)) in [
                    (Some(empty.clone()), t!("Not reported"), Some(NoInternet)),
                    (Some(mixed.clone()), "2001:db8::53", Some(Portal)),
                    (Some(broken.clone()), t!("Unknown"), Some(Portal)),
                    (Some(partial.clone()), t!("Unknown"), Some(Portal)),
                    (retired.clone(), t!("Unknown"), None),
                ].into_iter().enumerate() {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let detail = {
                        let at = start + Duration::from_millis(i as u64);
                        monitor.complete_offline_wifi_details(i as u64 + 1, at, at, sample, None);
                        bp.sys_status = monitor.offline_cached_at(at);
                        let (root, _) = scoped_default_network(Wifi::Connected, false,
                            bp.sys_status.controls.scoped_wifi_readback());
                        assert!(root.detail_value().split_once("DNS ").is_some_and(|(_, dns)| dns.starts_with(expected)));
                        assert_eq!(root.reachability, reachability.unwrap_or_default());
                        live_details_frame(&mut bp, &ctx, &mut textures, false)
                    };
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let detail = {
                        let _ = i;
                        let (root, _) = scoped_default_network(Wifi::Connected, false, sample.as_ref());
                        assert!(root.detail_value().split_once("DNS ").is_some_and(|(_, dns)| dns.starts_with(expected)));
                        assert_eq!(root.reachability, reachability.unwrap_or_default());
                        projected_details_frame(&mut bp, &ctx, &mut textures, false,
                            Wifi::Connected, false, sample.as_ref(), None)
                    };
                    assert!(detail.iter().any(|value| value == expected));
                    if expected != t!("Not reported") {
                        assert!(!detail.iter().any(|value| value == t!("Not reported")));
                    }
                    if let Some(status) = reachability {
                        assert!(detail.iter().any(|value| value.contains(default_network_details::wifi_reachability_label(status))));
                    }
                }
            });
        }
    }

    // Explicit user operations use separate real input frames. The neutral
    // painter must never turn a receipt into a second Back or re-open, while
    // a new A still activates the actual fully visible Back row.
    #[test]
    fn m35b_network_details_neutral_receipts_and_explicit_back_keep_visit_proof() {
        use net_diag::{ScopedWifiReadback, WifiReachability::Portal};
        let ctx = egui::Context::default();
        ::ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = INTERNET;
        bp.settings.last_row_index = Some(0);
        bp.scroller("rows").pos = 31.0;
        bp.scroller("rows").target = 48.0;
        open_projected_details_fixture(&mut bp, &ctx, &mut textures);
        let opened = bp.settings.network_details.opened_at().unwrap();
        let visit = network_details_visit(&bp);
        let mut sample = net_diag::bracketed_wifi_dns_fixture("", "", 2).unwrap();
        sample.network.detail.dns = vec!["192.0.2.53".into()];
        let current = (sample.clone(), opened + Duration::from_micros(1));
        let fresh = ScopedWifiReadback::for_visit(Some(&current), opened).expect("strictly post-open");
        for covered in [false, true, false] {
            let detail = projected_details_frame(&mut bp, &ctx, &mut textures, covered,
                Wifi::Connected, false, Some(fresh), None).join("
");
            assert!(detail.contains("192.0.2.53"));
            assert!(detail.contains(default_network_details::wifi_reachability_label(Portal)));
            assert_eq!(bp.settings.network_details.opened_at(), Some(opened));
        }
        assert_eq!(bp.focus.current, Some(network_details::back_id()));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1080.0, 1770.0));
        let projected = project_scoped_network_details(Wifi::Connected, false, Some(fresh),
            false, Some([(None, false), (None, false)]));
        let mut closes = 0;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            if network_details_open(&bp) {
                assert_eq!(bp.focus.current, Some(network_details::back_id()));
                draw_projected_network_details(&mut bp, ui, screen, 12.0, 1.0, &projected, None, None, 0.0);
                if !network_details_open(&bp) { closes += 1; }
            }
        });
        textures.finish(&mut output);
        assert_eq!(closes, 1, "actual Back row activation must close exactly one layer");
        assert!(!network_details_open(&bp));
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(network_details_visit(&bp), visit);
        assert!(bp.settings.network_details.opened_at().is_none());
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (31.0,48.0));
        let entry = network_details::entry_id();
        let row = Rect::from_min_size(pos2(220.0,100.0), vec2(380.0,64.0));
        // A same-return input is still owned by the child; the existing
        // transition drains it before the root row gets its live geometry.
        let mut stale_activated = false;
        let mut returned = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            apply_network_transition_focus(&mut bp);
            stale_activated |= bp.focus.item(ui, entry, row, screen, Place::Bar).activated;
        });
        textures.finish(&mut returned);
        assert!(!stale_activated && !network_details_open(&bp));
        assert_eq!(bp.focus.current,Some(entry));

        open_projected_details_fixture(&mut bp,&ctx,&mut textures);
        let reopened = bp.settings.network_details.opened_at().unwrap();
        assert!(reopened >= opened);
        // No sleep or wall-clock assumption: exact boundary/earlier samples
        // are stale even if their delivery happens on a new visible visit.
        let stale = (sample.clone(), reopened);
        let late = ScopedWifiReadback::for_visit(Some(&stale), reopened);
        assert!(late.is_none());
        let expired = projected_details_frame(&mut bp,&ctx,&mut textures,false,
            Wifi::Connected,false,late,None).join("
");
        assert!(!expired.contains("192.0.2.53"));
        let new = (sample, reopened + Duration::from_micros(1));
        let valid = ScopedWifiReadback::for_visit(Some(&new), reopened);
        assert!(valid.is_some());
        assert!(projected_details_frame(&mut bp,&ctx,&mut textures,false,
            Wifi::Connected,false,valid,None).join("
").contains("192.0.2.53"));
        assert!(close_network_details(&mut bp));
        assert!(!close_network_details(&mut bp), "duplicate close cannot pop another owner");
        assert_eq!(bp.page(),Page::Settings);
    }

    #[test]
    fn default_network_reads_name_and_signal_only_from_the_admitted_route_group() {
        let mut sample = net_diag::ScopedWifiReadback {
            network: net_diag::WifiNetworkDetails {
                detail: net_diag::WifiConnectionDetail {
                    device: "wlan-fixture".into(),
                    ssid: "Profile Alias Must Not Leak".into(),
                    ip4_address: "192.0.2.34/24".into(),
                    directional_link_rates: Some(net_diag::WifiLinkRates {
                        tx_kbps: Some(866_700), rx_kbps: Some(600_000),
                    }),
                    ..Default::default()
                },
                proxy: net_diag::HttpProxyState::Unknown,
            },
            ap: Some(net_diag::WifiBroadcast { ssid: "Fixture Broadcast".into(), signal: Some(23) }),
            ipv6: net_diag::WifiIpv6Readback::default(),
            link_rate_kbps: Some(866_700),
            reachability: net_diag::WifiReachability::Unknown,
        };
        let (ready, group) = scoped_default_network(Wifi::Connected, false, Some(&sample));
        let signal = group.unwrap().ap.as_ref().unwrap().signal;
        assert_eq!(group.unwrap().link_rate_kbps, Some(866_700));
        assert_eq!(group.unwrap().network.detail.directional_link_rates, Some(net_diag::WifiLinkRates {
            tx_kbps: Some(866_700), rx_kbps: Some(600_000),
        }));
        assert_eq!(ready.ssid, Some("Fixture Broadcast"));
        assert_eq!(ready.ipv4, Some("192.0.2.34/24"));
        assert!(scoped_wifi_status(ready.link, ready.ssid, signal).contains("Fixture Broadcast (23%)"));
        for (link, busy) in [(Wifi::Connected, true), (Wifi::Disconnected, false)] {
            let (hidden, group) = scoped_default_network(link, busy, Some(&sample));
            assert!(group.is_none() && hidden.ssid.is_none() && hidden.ipv4.is_none());
        }
        sample.ap = None;
        let (anonymous, group) = scoped_default_network(Wifi::Connected, false, Some(&sample));
        assert!(group.is_some() && anonymous.ssid.is_none());
        assert_eq!(anonymous.ipv4, Some("192.0.2.34/24"));
        assert!(!anonymous.detail_value().contains("Profile Alias"));
    }

    #[test]
    fn w52_wifi_reachability_row_uses_only_the_admitted_group() {
        use net_diag::WifiReachability::*;
        let mut group = net_diag::ScopedWifiReadback {
            network: net_diag::WifiNetworkDetails {
                detail: net_diag::WifiConnectionDetail {
                    device: "wlan-fixture".into(), ip4_address: "192.0.2.34/24".into(),
                    gateway: "192.0.2.1".into(), ..Default::default()
                },
                proxy: net_diag::HttpProxyState::Unknown,
            },
            ap: Some(net_diag::WifiBroadcast { ssid: "Fixture broadcast".into(), signal: Some(75) }),
            ipv6: net_diag::WifiIpv6Readback::default(),
            link_rate_kbps: Some(866_700),
            reachability: Unknown,
        };
        for (value, label) in [
            (Unknown, t!("Unknown")), (NoInternet, t!("No Internet access")),
            (Portal, t!("Captive portal")), (Limited, t!("Limited Internet access")),
            (Full, t!("Connected")),
        ] {
            group.reachability=value;
            let (projection, admitted) = scoped_default_network(Wifi::Connected, false, Some(&group));
            assert_eq!(projection.reachability, value);
            assert_eq!(projection.ipv4, Some("192.0.2.34/24"));
            assert!(admitted.is_some());
            let Row::Info { label: title, value: displayed } = wifi_reachability_row(projection.reachability)
            else { panic!("reachability is a non-action read-only row") };
            assert_eq!(title, wifi_reachability_title());
            assert_eq!(displayed,label);
        }
        for (link, pending, sample) in [
            (Wifi::Connected, true, Some(&group)),
            (Wifi::Disconnected, false, Some(&group)),
            (Wifi::Connected, false, None),
        ] {
            let (projection, admitted) = scoped_default_network(link, pending, sample);
            assert_eq!(projection.reachability, Unknown);
            assert!(admitted.is_none());
        }
        group.network.detail.device.clear();
        let (projection, admitted) = scoped_default_network(Wifi::Connected, false, Some(&group));
        assert_eq!(projection.reachability, Unknown);
        assert!(admitted.is_none());
    }

    #[test]
    fn w52_default_network_rejects_an_unadmitted_group_without_hiding_a_current_link() {
        let mut group = net_diag::ScopedWifiReadback {
            network: net_diag::WifiNetworkDetails {
                detail: net_diag::WifiConnectionDetail {
                    device: "wlan-fixture".into(),
                    ip4_address: "192.0.2.34/24".into(),
                    ..Default::default()
                },
                proxy: net_diag::HttpProxyState::Automatic,
            },
            ap: Some(net_diag::WifiBroadcast { ssid: "Fixture broadcast".into(), signal: Some(75) }),
            ipv6: net_diag::WifiIpv6Readback {
                address: Some(("2001:db8::34".parse().unwrap(), 64)),
                gateway: None,
            },
            link_rate_kbps: Some(866_700),
            reachability: net_diag::WifiReachability::Unknown,
        };
        let (ready, admitted) = scoped_default_network(Wifi::Connected, false, Some(&group));
        assert_eq!(ready.ssid, Some("Fixture broadcast"));
        assert_eq!(ready.ipv4, Some("192.0.2.34/24"));
        assert!(admitted.unwrap().ipv6.address.is_some());

        for (link, unsettled, expected) in [
            (Wifi::Connected, true, Wifi::Unknown),
            (Wifi::Connecting, false, Wifi::Connecting),
            (Wifi::Connecting, true, Wifi::Unknown),
            (Wifi::Disconnected, false, Wifi::Disconnected),
        ] {
            let (readout, admitted) = scoped_default_network(link, unsettled, Some(&group));
            assert_eq!(readout.link, expected);
            assert!(admitted.is_none());
        }

        group.ap.as_mut().unwrap().ssid = "--".into();
        let (exact, admitted) = scoped_default_network(Wifi::Connected, false, Some(&group));
        assert_eq!(exact.ssid, Some("--"), "confirmed AP bytes, not an nmcli sentinel");
        assert!(admitted.is_some());
        group.ap.as_mut().unwrap().ssid = "   ".into();
        let (anonymous, admitted) = scoped_default_network(Wifi::Connected, false, Some(&group));
        assert_eq!(anonymous.ssid, None);
        assert_eq!(anonymous.ipv4, Some("192.0.2.34/24"));
        assert!(admitted.is_some());
        group.network.detail.device.clear();
        let (unverified, admitted) = scoped_default_network(Wifi::Connected, false, Some(&group));
        assert_eq!(unverified.link, Wifi::Connected);
        assert_eq!((unverified.ssid, unverified.ipv4), (None, None));
        assert!(admitted.is_none(), "reject AP, proxy, IPv6 and rate with the invalid group");
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m29p_default_internet_root_refreshes_gateway_owner_without_opening_details() {
        use crate::bigpicture::system::SystemMonitor;
        crate::builtin::with_language(i18n::Lang::English, || {
            let ctx = egui::Context::default();
            let now = Instant::now();
            let mut monitor = SystemMonitor::offline_test_monitor();
            let lease = net_diag::ScopedWifiReadback {
                network: net_diag::WifiNetworkDetails {
                    detail: net_diag::WifiConnectionDetail {
                        device: "wlan0".into(),
                        ssid: "Ignored profile alias".into(),
                        ip4_address: "192.0.2.10/24".into(),
                        gateway: "192.0.2.1".into(),
                        dns: vec!["192.0.2.53".into(), "2001:db8::53".into()],
                        ..Default::default()
                    },
                    proxy: net_diag::HttpProxyState::NotConfigured,
                },
                ap: Some(net_diag::WifiBroadcast { ssid: "Synthetic AP".into(), signal: Some(72) }),
                ipv6: net_diag::WifiIpv6Readback {
                    address: Some(("2001:db8::17".parse().unwrap(), 64)),
                    gateway: Some("fe80::1".parse().unwrap()),
                },
                link_rate_kbps: Some(866_700),
                reachability: net_diag::WifiReachability::Full,
            };
            monitor.seed_offline_network_details(
                Wifi::Connected,
                Some(lease.clone()),
                Some([Some("wlan0".into()), Some("wlan0".into())]),
                now,
                1,
            );
            let mut scanned_once = true;
            let status = monitor.offline_cached_at(now);
            let mut bp = BigPicture::default();
            bp.open_settings_at(INTERNET, 0.0);
            assert!(!bp.settings.network_details.is_open());

            // Fresh initial observation on Aurora Default root: both IPv4/IPv6 GWs shown, no duplicate read.
            refresh_internet_root_details(&mut monitor, &status, &mut scanned_once, false, false, false, false, &ctx);
            assert_eq!(monitor.queued_network_reads(), (false, false, false));
            let (projection, admitted) = project_internet_root_wifi(&status, false);
            let [_, Row::Info { value: detail, .. }] = default_network_readout_rows(
                projection, admitted.and_then(|g| g.ap.as_ref()).and_then(|a| a.signal),
            ) else { panic!("expected Network details info row") };
            assert!(detail.contains("IPv4 192.0.2.10/24"));
            assert!(detail.contains("IPv4 GW 192.0.2.1"));
            assert!(detail.contains("IPv6 2001:db8::17/64"));
            assert!(detail.contains("IPv6 GW fe80::1%wlan0"));
            assert!(detail.contains("DNS 192.0.2.53, 2001:db8::53"));

            // Staying on Aurora Default root (never opening details): default-route observation ages
            // past recheck while the Wi-Fi lease stays valid. Before readback finishes, missing
            // default-route evidence must not fabricate conflict or disconnect.
            monitor.age_offline_default_route_observation(Duration::from_secs(7));
            let aged_status = monitor.offline_cached_at(now);
            let (before_proj, _) = project_internet_root_wifi(&aged_status, false);
            assert_eq!(before_proj.gateway, Some("192.0.2.1"));
            assert_eq!(before_proj.reachability, net_diag::WifiReachability::Full);

            // Demo and exiting must NEVER schedule default-route, Wi-Fi, or scan work.
            let mut demo_scanned = false;
            for (demo, exiting) in [(true, false), (false, true), (true, true)] {
                refresh_internet_root_details(
                    &mut monitor, &aged_status, &mut demo_scanned, false, false, demo, exiting, &ctx,
                );
                assert!(!demo_scanned);
                assert_eq!(monitor.queued_network_reads(), (false, false, false));
            }
            // Steam launcher root does not consume default-route reconciliation, so it does not queue it.
            refresh_internet_root_details(
                &mut monitor, &aged_status, &mut scanned_once, true, true, false, false, &ctx,
            );
            assert_eq!(monitor.queued_network_reads(), (false, false, false));

            // Normal Aurora Default root queues the bounded passive default-route readback.
            refresh_internet_root_details(
                &mut monitor, &aged_status, &mut scanned_once, false, false, false, false, &ctx,
            );
            assert_eq!(monitor.queued_network_reads(), (true, false, false));
            assert!(!bp.settings.network_details.is_open());

            // Offline readback reports IPv4 default moved from wlan0 -> eth0 while IPv6 stayed on wlan0.
            let read_at = now + Duration::from_millis(2);
            let (read_default, read_wifi) = monitor.complete_offline_default_route_read(
                [Some("eth0".into()), Some("wlan0".into())],
                read_at,
            );
            assert!(read_default && !read_wifi);
            let after_status = monitor.offline_cached_at(read_at);
            let (after_proj, after_admitted) = project_internet_root_wifi(&after_status, false);
            assert_eq!(after_proj.gateway, None, "old IPv4 GW must be withdrawn after default moves to eth0");
            assert_eq!(after_proj.ipv4, Some("192.0.2.10/24"));
            assert_eq!(after_proj.dns, ["192.0.2.53", "2001:db8::53"]);
            assert_eq!(after_proj.reachability, net_diag::WifiReachability::Full);
            assert_eq!(after_admitted.unwrap().link_rate_kbps, Some(866_700));
            let detail_after = after_proj.detail_value();
            assert!(detail_after.contains("IPv4 GW Unknown"));
            assert!(!detail_after.contains("192.0.2.1 ·"));
            assert!(detail_after.contains("IPv6 2001:db8::17/64"));
            assert!(detail_after.contains("IPv6 GW fe80::1%wlan0"));
            assert!(detail_after.contains("DNS 192.0.2.53, 2001:db8::53"));

            // Wake revocation retires prior default-route evidence and rejects late pre-wake reports.
            let wake_at = read_at + Duration::from_millis(2);
            monitor.retire_offline_network_details_on_wake(wake_at);
            monitor.inject_offline_default_route_report(
                2,
                [Some("eth0".into()), Some("wlan0".into())],
                read_at,
            );
            assert_eq!(monitor.offline_cached_at(wake_at).controls.default_route_interfaces(), [None, None]);
            monitor.clear_offline_default_route_observation();
            // After wake, with a fresh connected status, Aurora Default root schedules again.
            monitor.seed_offline_network_details(Wifi::Connected, Some(lease), None, wake_at, 9);
            let post_wake = monitor.offline_cached_at(wake_at);
            refresh_internet_root_details(
                &mut monitor, &post_wake, &mut scanned_once, false, false, false, false, &ctx,
            );
            assert_eq!(monitor.queued_network_reads().0, true);
        });
    }

    #[test]
    fn m29p_internet_advanced_proxy_readback_tracks_current_wifi_only() {
        use crate::bigpicture::steam_ui::settings_paint;

        let make_group = |proxy: net_diag::HttpProxyState| net_diag::ScopedWifiReadback {
            network: net_diag::WifiNetworkDetails {
                detail: net_diag::WifiConnectionDetail {
                    device: "wlan0".into(),
                    ip4_address: "192.0.2.10/24".into(),
                    gateway: "192.0.2.1".into(),
                    ..Default::default()
                },
                proxy,
            },
            ap: Some(net_diag::WifiBroadcast { ssid: "Synthetic AP".into(), signal: Some(80) }),
            ipv6: net_diag::WifiIpv6Readback::default(),
            link_rate_kbps: Some(866_700),
            reachability: net_diag::WifiReachability::Full,
        };
        let leaked_raw = "http://user:secret@proxy.example.invalid:8080/auto.pac";
        assert_eq!(net_diag::nm_http_proxy_mode(leaked_raw), net_diag::HttpProxyState::Unknown);

        for (lang, expected_label, expected_auto, expected_unknown, expected_none) in [
            (i18n::Lang::SimplifiedChinese, "HTTP 代理", "自动", "未知", "无"),
            (i18n::Lang::French, "Proxy HTTP", "Automatique", "Inconnu", "Aucun"),
        ] {
            crate::builtin::with_language(lang, || {
                let auto_group = make_group(net_diag::HttpProxyState::Automatic);
                let none_group = make_group(net_diag::HttpProxyState::NotConfigured);
                let unknown_group = make_group(net_diag::nm_http_proxy_mode(leaked_raw));
                let wired_only = net_diag::EthernetReadback {
                    status: net_diag::EthernetStatus::Connected,
                    routes: Some(net_diag::EthernetRoutes {
                        device: Some("eth0".into()),
                        ipv4: "198.51.100.10/24".into(),
                        gateway4: "198.51.100.1".into(),
                        dns: vec!["198.51.100.53".into()],
                        reachability: net_diag::EthernetReachability::Full,
                        ..Default::default()
                    }),
                };

                let project_row = |link, unsettled, sample: Option<&net_diag::ScopedWifiReadback>| {
                    let (projection, _) = scoped_default_network(link, unsettled, sample);
                    let row = internet_advanced_proxy_row(projection.scoped_wifi_proxy_mode());
                    // Must be a non-activatable read-only Row::Info (never Button/Toggle/Choice).
                    let Row::Info { label, value } = row else {
                        panic!("HTTP Proxy readout must remain a read-only non-activatable Info row");
                    };
                    for forbidden in ["http://", "user", "secret", "proxy.example.invalid", "8080", "auto.pac"] {
                        assert!(!label.contains(forbidden) && !value.contains(forbidden));
                    }
                    (label, value)
                };

                // 1. Active Wi-Fi with Automatic proxy.method (distinct from inherited env hint).
                let (label, val_auto) = project_row(Wifi::Connected, false, Some(&auto_group));
                assert_eq!(label, expected_label);
                assert_eq!(val_auto, expected_auto);
                if lang == i18n::Lang::SimplifiedChinese {
                    assert_ne!(label, t!("Configured proxy"));
                }
                let legacy_without_scoped_proxy = default_network_details::project(
                    Wifi::Connected, Some("Synthetic AP"), false, None, None,
                );
                assert_eq!(legacy_without_scoped_proxy.scoped_wifi_proxy_mode(), net_diag::HttpProxyState::Unknown);

                // 2. Retired (unsettled / disconnected / missing / malformed) -> Unknown (no stale Automatic).
                assert_eq!(project_row(Wifi::Connected, true, Some(&auto_group)).1, expected_unknown);
                assert_eq!(project_row(Wifi::Disconnected, false, Some(&auto_group)).1, expected_unknown);
                assert_eq!(project_row(Wifi::Connected, false, None).1, expected_unknown);
                assert_eq!(project_row(Wifi::Connected, false, Some(&unknown_group)).1, expected_unknown);

                // 3. New-generation Wi-Fi with explicit None (NotConfigured).
                let (_, val_none) = project_row(Wifi::Connected, false, Some(&none_group));
                assert_eq!(val_none, expected_none);

                // 4. Ethernet-only: wired link is Connected/Full, while Wi-Fi proxy row remains Unknown.
                let wired_rows = ethernet_root_rows(&wired_only);
                assert_eq!(wired_rows.len(), 2);
                assert!(matches!(&wired_rows[0], Row::Info { label, value }
                    if label == t!("Ethernet") && value == t!("Connected")));
                assert!(matches!(&wired_rows[1], Row::Info { label, value }
                    if label == &format!("{} · {}", t!("Ethernet"), t!("Internet")) && value == t!("Connected")));
                for non_wifi in [Wifi::Disconnected, Wifi::Blocked, Wifi::Unavailable, Wifi::Unknown] {
                    assert_eq!(project_row(non_wifi, false, Some(&none_group)).1, expected_unknown);
                }

                // 5. Render at 100% and 150% text scale through the Steam skin Info row painters,
                // verifying unelided non-overlapping text and real texture consumption with zero actions.
                fn find_text<'a>(shape: &'a egui::Shape, exact: &str) -> Option<&'a egui::epaint::TextShape> {
                    match shape {
                        egui::Shape::Text(text) if text.galley.job.text == exact => Some(text),
                        egui::Shape::Vec(children) => children.iter().find_map(|c| find_text(c, exact)),
                        _ => None,
                    }
                }
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 400.0));
                for pct in [100_u8, 150] {
                    settings_paint::publish_native_text_scale(&ctx, pct);
                    let text_scale = settings_paint::text_scale_factor(pct);
                    for shown_value in [expected_auto, expected_unknown, expected_none] {
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                let p = ui.painter();
                                let s = 1.42_f32;
                                let width = 760.0_f32;
                                let pad_x = steam_skin_settings::settings_field_inset(width, s);
                                let inner_w = (width - 2.0 * pad_x).max(1.0);
                                let label_font = settings_paint::with_text_scale(w::font(16.0 * s), text_scale);
                                let val_font = settings_paint::with_text_scale(w::font(16.0 * s), text_scale);
                                if text_scale != 1.0 {
                                    let label_g = layout_wrapped(p, &label, label_font,
                                        steam_skin_settings::COLOR_INFO_LABEL, inner_w, usize::MAX);
                                    let val_g = layout_wrapped(p, shown_value, val_font,
                                        steam_skin_settings::COLOR_INFO_VALUE, inner_w, usize::MAX);
                                    let h = SettingsPageLayout::steam_wrapped_info_row_height(
                                        label_g.size().y, val_g.size().y, s,
                                    );
                                    let rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(width, h));
                                    steam_skin_settings::paint_wrapped_settings_info(p, rect, pad_x, label_g, val_g, s);
                                } else {
                                    let rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(width, 46.5 * s));
                                    steam_skin_settings::paint_settings_value_row(
                                        p, rect, &label, None, shown_value, false,
                                    );
                                }
                            },
                        );
                        textures.with_frame(&mut out, |frame, output| {
                            let atlas = frame.image(egui::TextureId::default())
                                .expect("font atlas uploaded");
                            assert!(atlas.size[0] > 0 && atlas.size[1] > 0);
                            let l = output.shapes.iter().find_map(|s| find_text(&s.shape, &label))
                                .unwrap_or_else(|| panic!("missing label {label} at {pct}%"));
                            let v = output.shapes.iter().find_map(|s| find_text(&s.shape, shown_value))
                                .unwrap_or_else(|| panic!("missing value {shown_value} at {pct}%"));
                            assert!(!l.galley.elided && !v.galley.elided);
                            let lb = l.galley.rect.translate(l.pos.to_vec2());
                            let vb = v.galley.rect.translate(v.pos.to_vec2());
                            assert!(!lb.intersects(vb), "label and value must not overlap at {pct}%: {lb:?} vs {vb:?}");
                        });
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod wave23_clock_tests {
    use super::*;

    fn fixture_at(sync: bool, zone: &str, sampled_at: Instant) -> ClockProbeReceipt {
        ClockProbeReceipt {
            diagnostic: ClockDiagSnapshot {
                timedatectl: Some(net_diag::TimedatectlInfo { ntp_synchronized: Some(sync), ..Default::default() }),
                chrony: None, http_utc: None, status: clock_recovery::ClockRecoveryStatus::Synced,
                checked_unix: 1_800_000_000,
            },
            readback: Some((sync, zone.to_owned())),
            sampled_at,
        }
    }

    fn witness(generation: u64, sampled_at: Instant, sync: bool, zone: &str) -> clock_recovery::ClockReadbackWitness {
        clock_recovery::ClockReadbackWitness {
            generation,
            sampled_at,
            value: (sync, zone.to_owned()),
        }
    }

    #[test]
    fn first_system_projection_uses_valid_shared_readback_with_zero_local_probes() {
        let mut bp = BigPicture::default();
        let now = Instant::now();
        observe_clock_readback(&mut bp.settings, 4, now, Some(1_800_000_000), Some(witness(1, now, false, "Etc/UTC")));
        assert!(!bp.settings.clock_readback.reserve(false, now));
        let text = format_clock_diag_status_at(&bp, 4, now, Some(1_800_000_000));
        assert!(text.contains(t!("NTP unsynced")) && text.contains("Etc/UTC"));
        // Reading the old immutable view after a wake cannot leak its previous result.
        assert_eq!(format_clock_diag_status_at(&bp, 5, now, Some(1_800_000_000)), t!("NTP unknown"));
        assert!(bp.settings.clock_rx.is_none());
    }

    #[test]
    fn pending_probe_is_coalesced_across_wakes_and_late_results_cannot_publish() {
        let mut s = SettingsState::default();
        let now = Instant::now();
        observe_clock_readback(&mut s, 0, now, Some(1000), None);
        assert!(s.clock_readback.reserve(false, now));
        for epoch in [1, 2, 2] {
            observe_clock_readback(&mut s, epoch, now, Some(1000), None);
            assert!(!s.clock_readback.reserve(false, now));
            assert!(!s.clock_readback.reserve(true, now));
        }
        accept_clock_result(&mut s, Err(std::sync::mpsc::TryRecvError::Empty), now);
        assert!(!s.clock_readback.reserve(false, now));
        accept_clock_result(&mut s, Ok(fixture_at(true, "Etc/UTC", now)), now);
        assert!(s.clock_probe.is_none() && s.clock_readback.local.is_none());
        assert!(s.clock_readback.reserve(false, now));
        accept_clock_result(&mut s, Ok(fixture_at(false, "Asia/Tokyo", now)), now);
        assert_eq!(s.clock_readback.local_fresh_at(now), Some(&(false, "Asia/Tokyo".into())));
        assert!(s.clock_probe.is_some());
        assert!(!s.clock_readback.reserve(false, now));
        observe_clock_readback(&mut s, 3, now, Some(1000), None);
        assert!(s.clock_probe.is_none() && s.clock_readback.local.is_none());
    }

    #[test]
    fn forward_and_backward_wall_steps_mask_old_shared_values_without_a_synthetic_wake() {
        for wall in [500, 1500] {
            let mut s = SettingsState::default();
            let now = Instant::now();
            let after = now + Duration::from_secs(1);
            let cached = Some(witness(1, now, true, "Etc/UTC"));
            observe_clock_readback(&mut s, 8, now, Some(1000), cached.clone());
            observe_clock_readback(&mut s, 8, after, Some(wall), cached.clone());
            assert_eq!(s.clock_readback.epoch, Some(8));
            assert!(s.clock_readback.shared.is_none());
            assert!(s.clock_readback.reserve(false, after));
            observe_clock_readback(&mut s, 8, after, Some(wall), cached);
            assert!(s.clock_readback.shared.is_none() && !s.clock_readback.reserve(false, after));
            accept_clock_result(&mut s, Ok(fixture_at(false, "Asia/Tokyo", after)), after);
            assert_eq!(s.clock_readback.local_fresh_at(after), Some(&(false, "Asia/Tokyo".into())));
            let fresh = witness(2, after, false, "Asia/Tokyo");
            observe_clock_readback(&mut s, 8, after, Some(wall), Some(fresh.clone()));
            assert_eq!(s.clock_readback.shared, Some(fresh));
            assert!(s.clock_readback.local.is_none() && !s.clock_readback.reserve(false, after));
        }
    }

    #[test]
    fn w53_explicit_clock_diag_and_sync_override_cached_readback_and_survive_same_wake_shared_refresh() {
        use clock_recovery::ClockRecoveryStatus as Status;
        let mut bp = BigPicture::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let t2 = t1 + Duration::from_secs(1);
        let t3 = t2 + Duration::from_secs(1);
        let wall = 1_800_000_000;
        let cached = Some(witness(1, t0, true, "Etc/UTC"));
        observe_clock_readback(&mut bp.settings, 8, t0, Some(wall), cached.clone());
        assert!(format_clock_diag_status_at(&bp, 8, t0, Some(wall)).contains("Etc/UTC"));

        let start = |bp: &mut BigPicture, now| {
            assert!(bp.settings.clock_readback.reserve(true, now));
            let (tx, rx) = std::sync::mpsc::channel();
            bp.settings.clock_rx = Some(rx);
            tx
        };
        let tx = start(&mut bp, t1);
        let generation = bp.settings.clock_readback.generation;
        assert_eq!(format_clock_diag_status_at(&bp, 8, t1, Some(wall + 1)),
            t!("Probing NTP and HTTP Date…"));

        let refreshed = Some(witness(2, t2, true, "Etc/UTC"));
        observe_clock_readback(&mut bp.settings, 8, t2, Some(wall + 2), refreshed.clone());
        assert_eq!(bp.settings.clock_readback.generation, generation);
        assert!(bp.settings.clock_readback.explicit_pending());
        assert!(!bp.settings.clock_readback.reserve(true, t2));

        let mut detailed = fixture_at(true, "Asia/Tokyo", t1);
        detailed.diagnostic.chrony = Some(net_diag::parse_chronyc_tracking("Leap status : Not synchronised\n"));
        detailed.diagnostic.http_utc = Some(wall + 1);
        assert!(tx.send(detailed).is_ok());
        let receipt = bp.settings.clock_rx.as_ref().unwrap().try_recv();
        accept_clock_result(&mut bp.settings, receipt, t2);
        let report = format_clock_diag_status_at(&bp, 8, t2, Some(wall + 2));
        assert!(report.contains(t!("Waiting for NTP sync")) && report.contains("HTTP Date OK"));
        assert!(report.contains("Asia/Tokyo") && !report.contains("Etc/UTC"));

        let tx = start(&mut bp, t2);
        let mut refused = fixture_at(false, "discarded", t2);
        refused.diagnostic.timedatectl = None;
        refused.diagnostic.http_utc = Some(wall + 2);
        refused.readback = None;
        assert!(tx.send(refused).is_ok());
        let receipt = bp.settings.clock_rx.as_ref().unwrap().try_recv();
        accept_clock_result(&mut bp.settings, receipt, t2);
        observe_clock_readback(&mut bp.settings, 8, t3, Some(wall + 3),
            Some(witness(3, t3, true, "America/New_York")));
        let report = format_clock_diag_status_at(&bp, 8, t3, Some(wall + 3));
        assert!(report.contains(t!("NTP unknown")) && report.contains("HTTP Date OK"));
        assert!(!report.contains("America/New_York") && !report.contains(t!("NTP synced")));

        let expiry = t2 + clock_recovery::CLOCK_READBACK_MAX_AGE;
        observe_clock_readback(&mut bp.settings, 8, expiry,
            Some(wall + 2 + clock_recovery::CLOCK_READBACK_MAX_AGE.as_secs()),
            Some(witness(4, expiry, true, "Etc/UTC")));
        let report = format_clock_diag_status_at(&bp, 8, expiry,
            Some(wall + 2 + clock_recovery::CLOCK_READBACK_MAX_AGE.as_secs()));
        assert!(report.contains("Etc/UTC") && !report.contains("HTTP Date OK"));

        for status in [
            Status::ColdBootEpochDetected { local_utc: 0, anchor_utc: wall },
            Status::SkewDetectedViaHttpDate { local_utc: wall, network_utc: wall + 120, delta_secs: 120 },
        ] {
            let mut sync = BigPicture::default();
            observe_clock_readback(&mut sync.settings, 8, t0, Some(wall), cached.clone());
            let mut prior = fixture_at(false, "Etc/UTC", t0).diagnostic;
            prior.status = status;
            sync.settings.clock_probe = Some((t0, prior));
            prepare_clock_sync(&mut sync, 8, t1, Some(wall + 1));
            assert!(sync.settings.clock_probe.is_none());
            sync.clock_recovery_status = Status::SyncInProgress;
            let progress = format_clock_diag_status_at(&sync, 8, t1, Some(wall + 1));
            assert!(progress.starts_with(clock_diag_recovery_prefix(status).unwrap().as_str()));
            assert!(progress.contains(t!("Probing NTP and HTTP Date…")) && !progress.contains("Etc/UTC"));
        }

        for (epoch, stepped_wall) in [(9, wall + 2), (8, wall + 500)] {
            let mut stale = BigPicture::default();
            observe_clock_readback(&mut stale.settings, 8, t0, Some(wall), cached.clone());
            let tx = start(&mut stale, t1);
            observe_clock_readback(&mut stale.settings, epoch, t2, Some(stepped_wall), None);
            assert!(!stale.settings.clock_readback.explicit_pending());
            assert!(tx.send(fixture_at(true, "Asia/Tokyo", t2)).is_ok());
            let receipt = stale.settings.clock_rx.as_ref().unwrap().try_recv();
            accept_clock_result(&mut stale.settings, receipt, t2);
            assert!(stale.settings.clock_probe.is_none());
            assert_eq!(format_clock_diag_status_at(&stale, epoch, t2, Some(stepped_wall)), t!("NTP unknown"));
        }
    }

    #[test]
    fn m29yg_clock_diagnostic_same_value_witness_and_private_proof_expiry() {
        let mut bp = BigPicture::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let old = witness(1, t0, true, "Etc/UTC");
        let fresh_same = witness(2, t1, true, "Etc/UTC");

        observe_clock_readback(&mut bp.settings, 8, t0, Some(1_800_000_000), Some(old.clone()));
        assert_eq!(bp.settings.clock_readback.shared_fresh_at(t0), Some(&(true, "Etc/UTC".into())));

        // Wall step on wake=8 rejects the pre-step witness even though value matches,
        // then immediately accepts a fresh post-step witness with the same (true, Etc/UTC).
        observe_clock_readback(&mut bp.settings, 8, t1, Some(1_800_000_500), Some(old.clone()));
        assert!(bp.settings.clock_readback.shared.is_none());
        assert_eq!(format_clock_diag_status_at(&bp, 8, t1, Some(1_800_000_500)), t!("NTP unknown"));

        observe_clock_readback(&mut bp.settings, 8, t1, Some(1_800_000_500), Some(fresh_same.clone()));
        assert_eq!(bp.settings.clock_readback.shared, Some(fresh_same.clone()));
        assert!(format_clock_diag_status_at(&bp, 8, t1, Some(1_800_000_500)).contains(t!("NTP synced")));

        // Interleaved stale witness cannot replace the newer post-step witness.
        observe_clock_readback(&mut bp.settings, 8, t1, Some(1_800_000_500), Some(old));
        assert_eq!(bp.settings.clock_readback.shared, Some(fresh_same));

        // Shared becomes unavailable; private fallback succeeds and stays valid until 20s.
        let t2 = t1 + Duration::from_secs(2);
        observe_clock_readback(&mut bp.settings, 8, t2, Some(1_800_000_502), None);
        assert!(bp.settings.clock_readback.shared.is_none());
        assert!(bp.settings.clock_readback.reserve(false, t2));
        accept_clock_result(&mut bp.settings, Ok(fixture_at(true, "Etc/UTC", t2)), t2);
        let just_before_expiry = t2 + clock_recovery::CLOCK_READBACK_MAX_AGE - Duration::from_millis(1);
        assert!(format_clock_diag_status_at(&bp, 8, just_before_expiry, Some(1_800_000_521)).contains(t!("NTP synced")));

        // Crossing 20s on the same wake with normal wall advance expires the private proof
        // back to NTP unknown and allows a single rate-limited retry.
        assert_eq!(cached_network_clock_status_at(&bp, 8, just_before_expiry, Some(1_800_000_521), None), Some(t!("NTP synced")));
        let expired = t2 + clock_recovery::CLOCK_READBACK_MAX_AGE;
        assert_eq!(cached_network_clock_status_at(&bp, 8, expired, Some(1_800_000_522), None), None);
        assert_eq!(format_clock_diag_status_at(&bp, 8, expired, Some(1_800_000_522)), t!("NTP unknown"));
        observe_clock_readback(&mut bp.settings, 8, expired, Some(1_800_000_522), None);
        assert!(bp.settings.clock_readback.local.is_none() && bp.settings.clock_probe.is_none());
        assert!(bp.settings.clock_readback.reserve(false, expired));
        accept_clock_result(&mut bp.settings, Err(std::sync::mpsc::TryRecvError::Disconnected), expired);
        let soon = expired + Duration::from_secs(5);
        observe_clock_readback(&mut bp.settings, 8, soon, Some(1_800_000_527), None);
        assert!(!bp.settings.clock_readback.reserve(false, soon));
        assert_eq!(format_clock_diag_status_at(&bp, 8, soon, Some(1_800_000_527)), t!("NTP unknown"));
    }

    #[test]
    fn disconnection_and_shared_replacement_never_reuse_old_ntp_or_reprobe_each_frame() {
        let mut s = SettingsState::default();
        let now = Instant::now();
        observe_clock_readback(&mut s, 1, now, Some(1000), None);
        assert!(s.clock_readback.reserve(false, now));
        observe_clock_readback(&mut s, 1, now, Some(1000), Some(witness(1, now, true, "Etc/UTC")));
        accept_clock_result(&mut s, Ok(fixture_at(false, "Asia/Tokyo", now)), now);
        assert!(s.clock_probe.is_none());
        observe_clock_readback(&mut s, 2, now, Some(1000), None);
        assert!(s.clock_readback.reserve(false, now));
        accept_clock_result(&mut s, Err(std::sync::mpsc::TryRecvError::Disconnected), now);
        for _ in 0..8 {
            observe_clock_readback(&mut s, 2, now, Some(1000), None);
            assert!(!s.clock_readback.reserve(false, now));
        }
        assert!(s.clock_readback.local.is_none() && s.clock_readback.shared.is_none());
    }

    #[test]
    fn strict_local_fixture_never_promotes_missing_ambiguous_or_malformed_properties() {
        assert_eq!(local_clock_properties("Timezone=Etc/UTC\nNTPSynchronized=no"), Some((false,"Etc/UTC".into())));
        for raw in ["", "NTPSynchronized=yes", "Timezone=UTC", "NTPSynchronized=maybe\nTimezone=UTC",
            "NTPSynchronized=yes\nNTPSynchronized=no\nTimezone=UTC", "NTPSynchronized=yes\nTimezone=../UTC",
            "NTPSynchronized=yes\nTimezone=UTC\nTimezone=UTC"] {
            assert_eq!(local_clock_properties(raw), None);
        }
    }
}

#[cfg(test)]
mod wave8_settings_tests {
    use super::*;

    #[test]
    fn localized_audio_badges_distinguish_output_kinds_and_profile_fallback() {
        use audio_mixer::AudioDeviceKind::*;
        assert_eq!(WiredHeadphones.display_name(false), t!("Wired Headphones"));
        assert_eq!(BluetoothHandsfree.display_name(false), t!("Bluetooth Headset (HFP/HSP)"));
        assert_eq!(audio_profile_label("High Fidelity (A2DP)"), t!("High Fidelity (A2DP)"));
        assert_eq!(audio_profile_label("Off"), t!("Off"));
        assert_eq!(audio_profile_label("Unlisted vendor profile"), "Unlisted vendor profile");
    }

    #[test]
    fn switching_recording_off_is_quiet_but_configuration_errors_are_never_hidden() {
        use recording::{
            RecordingConfigCommit, RecordingConfigUpdateError as UpdateErr,
            RecordingMode::{Background, Manual, Off},
            RecordingScope, RecordingTeardownOutcome as Teardown,
        };
        let clean = |mode| Ok(RecordingConfigCommit { mode, teardown: Teardown::Clean });
        assert_eq!(recording_mode_feedback(clean(Off), || unreachable!()), None);
        for mode in [Manual, Background] {
            assert_eq!(recording_mode_feedback(clean(mode), || "active".into()).as_deref(), Some("active"));
        }
        // Injected persistence write failure: maps cleanly to settings-save failure
        // without leaking private path text.
        let err = std::io::Error::other("write failed: fixture/private/path");
        let shown = recording_mode_feedback(Err(UpdateErr::Persist(err)), || unreachable!()).unwrap();
        assert_eq!(shown, t!("Could not save settings."));
        assert!(!shown.contains("fixture/private"));
        for (kind, expected) in [
            (std::io::ErrorKind::StorageFull, t!("Recording destination volume is full")),
            (std::io::ErrorKind::QuotaExceeded, t!("Recording destination filesystem quota exceeded")),
        ] {
            assert_eq!(
                recording_mode_feedback(Err(UpdateErr::Persist(kind.into())), || unreachable!()).as_deref(),
                Some(expected),
            );
        }
        // Preflight refusal keeps its truthful localized reason, not save failure.
        let preflight = recording_mode_feedback(
            Err(UpdateErr::Preflight {
                kind: std::io::ErrorKind::WouldBlock,
                reason: "Wait for the manual recording to finish saving",
            }),
            || unreachable!(),
        ).unwrap();
        assert_eq!(preflight, i18n::tr("Wait for the manual recording to finish saving"));
        assert_ne!(preflight, t!("Could not save settings."));

        // Committed Off with an active close worker still running: confirms Off
        // and truthfully reports Stopping without claiming early worker exit.
        let scope = RecordingScope { account: 7, app_id: 42, session: 9, output: "synthetic".into() };
        let stopping = recording_mode_feedback(
            Ok(RecordingConfigCommit {
                mode: Off,
                teardown: Teardown::Stopping { scope: Some(scope.clone()), job_id: Some(71) },
            }),
            || unreachable!(),
        ).unwrap();
        assert_eq!(stopping, format!("{} · {}", t!("Recording off"), t!("Stopping…")));
        assert_ne!(stopping, t!("Could not save settings."));

        // Committed Off with a failed close worker spawn: confirms Off and reports
        // privacy-safe teardown failure, never false settings-save error or paths.
        let failed = recording_mode_feedback(
            Ok(RecordingConfigCommit {
                mode: Off,
                teardown: Teardown::Failed {
                    scope: Some(scope.clone()),
                    job_id: Some(72),
                    reason: "Failed to spawn recording save worker",
                    recovery_path: Some("fixture/private/recovery".into()),
                },
            }),
            || unreachable!(),
        ).unwrap();
        assert_eq!(
            failed,
            format!("{} · {}", t!("Recording off"), recording::capture_save_failure_label("Failed to spawn recording save worker")),
        );
        assert_ne!(failed, t!("Could not save settings."));
        assert!(!failed.contains("fixture/private"));

        // Raw/unclassified teardown diagnostic must stay privacy-safe too.
        let raw_failed = recording_mode_feedback(
            Ok(RecordingConfigCommit {
                mode: Off,
                teardown: Teardown::Failed {
                    scope: Some(scope),
                    job_id: Some(73),
                    reason: "close failed: fixture/private/socket",
                    recovery_path: None,
                },
            }),
            || unreachable!(),
        ).unwrap();
        assert_eq!(raw_failed, format!("{} · {}", t!("Recording off"), t!("Recording save not confirmed")));
        assert_ne!(raw_failed, t!("Could not save settings."));
        assert!(!raw_failed.contains("fixture/private"));
    }

    #[test]
    fn w10_wifi_peer_name_does_not_mix_metadata_or_line_overrides() {
        assert_eq!(steam_wifi_card_title("A (guest) 5G", None), "A (guest) 5G");
        assert_eq!(steam_wifi_card_title("A\nB\u{202e}C", None), "A B C");
        assert_eq!(steam_wifi_card_title("\t", None), t!("Unknown"));
        let name = "Cafe (73%)";
        assert_eq!(steam_wifi_card_title(name, None), name);
        let pending = steam_wifi_card_title(name, Some(WifiCardPhase::Connecting));
        assert!(pending.starts_with(name) && pending.ends_with(t!("Connecting…")));
        assert_eq!(WifiCardPhase::Connecting.failure_label(), None);
        let failed = WifiCardPhase::Unconfirmed;
        assert_eq!(steam_wifi_card_title(name, Some(failed)), name);
        assert_eq!(failed.failure_label(), Some(t!("Wi-Fi connection not confirmed.")));
    }

    #[test]
    fn w10_wifi_peer_attempt_does_not_leak_to_duplicate_ssid_or_stale_receipt() {
        let row = |id: &str| net_diag::WifiNetwork {
            ssid: "Offline reference only".into(), bssid: id.into(), security: net_diag::WifiSecurity::Wpa2,
            signal: None, band: Default::default(), in_use: false, saved: false, saved_uuid: None,
        };
        let a = row("02:00:00:00:00:01");
        let b = row("02:00:00:00:00:02");
        let scan = [a.clone(), b.clone()];
        let now = Instant::now();
        let attempt = WifiCardAttempt { target: WifiOrigin::ap(&a, &scan), scope: wifi_synthetic_visit(), ticket: 41,
            scan_epoch: 4, before_receipt: 9, started: now, started_frame: 1 };
        let phase = |net, epoch, receipt, busy, result| attempt.phase(net, &scan, epoch, receipt, busy, result, now);
        assert_eq!(phase(&a, 4, 9, true, false), Some(WifiCardPhase::Connecting));
        assert_eq!(phase(&b, 4, 9, true, false), None);
        assert_eq!(phase(&a, 5, 9, true, false), None);
        assert_eq!(phase(&a, 4, 9, false, true), None);
        assert_eq!(phase(&a, 4, 10, false, true), Some(WifiCardPhase::Unconfirmed));
        assert_eq!(phase(&a, 5, 10, false, true), None);
        assert_eq!(phase(&a, 4, 11, false, true), None);
        let active = net_diag::WifiNetwork { in_use: true, ..a.clone() };
        let other = net_diag::WifiNetwork { in_use: true, ..b.clone() };
        assert_eq!(phase(&active, 4, 10, false, true), None);
        assert!(attempt.target.confirmed_active(&[b.clone(), active.clone()]));
        assert!(!attempt.target.confirmed_active(&[a.clone(), other.clone()]));
        assert!(!attempt.target.confirmed_active(&[active, other]));
        assert_eq!(attempt.phase(&a, &[a.clone(),a.clone()], 4, 9, true, false, now), None);
        assert_eq!(attempt.phase(&a, &scan, 4, 9, true, false, now + Duration::from_secs(25)), None);
    }

    #[test]
    fn recording_quota_reopens_from_saved_bounds_without_touching_clips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recording.json");
        let clip = dir.path().join("saved-clip.mp4");
        std::fs::write(&clip, b"synthetic clip").unwrap();
        let original = recording::RecordingConfig {
            mode: recording::RecordingMode::Manual,
            max_storage_gb: 1,
            buffer_minutes: 45,
            ..Default::default()
        };
        recording::save_config_to(&path, &original).unwrap();
        let mut saved = recording::load_config_from(&path);
        let no_write = |_: recording::RecordingConfig| -> std::io::Result<()> { panic!("a quota bound must not write") };
        let no_error = |_: Action| { panic!("a successful quota update must not emit an error"); };
        change_recording_storage_limit(&saved, -1, no_write, no_error);
        assert!(matches!(
            recording_storage_row(&saved),
            Row::Choice { at_start: true, at_end: false, slider_fraction: Some(f), .. } if f == 0.0
        ));
        for limit in [4, 8, 16, 32, 48, 64] {
            change_recording_storage_limit(&saved, 1, |next| recording::save_config_to(&path, &next), no_error);
            saved = recording::load_config_from(&path);
            assert_eq!(saved.max_storage_gb, limit);
        }
        assert!(matches!(
            recording_storage_row(&saved),
            Row::Choice { at_start: false, at_end: true, slider_fraction: Some(f), .. } if f == 1.0
        ));
        change_recording_storage_limit(&saved, 1, no_write, no_error);
        assert_eq!(saved.mode, original.mode);
        assert_eq!(saved.buffer_minutes, original.buffer_minutes);
        assert_eq!(saved.quality, original.quality);
        assert_eq!(std::fs::read(clip).unwrap().as_slice(), b"synthetic clip");
    }

    #[test]
    fn recording_quota_failed_write_reports_error_without_optimistic_readback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recording.json");
        let saved = recording::RecordingConfig { max_storage_gb: 8, ..Default::default() };
        recording::save_config_to(&path, &saved).unwrap();
        let mut actions = Vec::new();
        change_recording_storage_limit(
            &saved,
            1,
            |next| {
                assert_eq!(next.max_storage_gb, 16);
                // A file cannot host a child; this fails even as administrator.
                recording::save_config_to(&path.join("blocked.json"), &next)
            },
            |action| actions.push(action),
        );
        assert!(matches!(actions.as_slice(), [Action::Toast(error)] if !error.is_empty()));
        let reopened = recording::load_config_from(&path);
        assert_eq!(reopened.max_storage_gb, 8);
        assert!(matches!(
            recording_storage_row(&reopened),
            Row::Choice { label, value, slider_fraction: Some(f), .. }
                if label.contains('8') && value.starts_with('8') && f == 7.0 / 63.0
        ));
    }

    #[test]
    fn wifi_cancel_resolves_unique_live_rows_and_never_an_unrelated_forget() {
        let ap = |ssid: &str, bssid: &str| net_diag::WifiNetwork {
            ssid: ssid.into(), bssid: bssid.into(), security: net_diag::WifiSecurity::Wpa2,
            signal: None, band: Default::default(), in_use: false, saved: false, saved_uuid: None,
        };
        let a = ap("A", "02:00:00:00:00:AA");
        let b = ap("B", "02:00:00:00:00:BB");
        let origin = WifiOrigin::ap(&a, &[a.clone(), b.clone()]);
        let safe = wifi_row("net-wifi-scan");
        let same_ssid = ap("A", &b.bssid);
        let moved = ap("A", &a.bssid.to_ascii_lowercase());
        assert_eq!(
            origin.resolve(&[same_ssid, moved.clone()], &[]),
            wifi_row(&wifi_ap_key(1, &moved.bssid)),
        );
        assert_eq!(origin.resolve(std::slice::from_ref(&b), &[]), safe);
        assert_eq!(origin.resolve(&[a.clone(), ap("B", &moved.bssid)], &[]), safe);
        assert_eq!(origin.resolve(&[ap("B", &a.bssid)], &[]), safe);
        assert_eq!(
            origin.resolve(&[net_diag::WifiNetwork { security: net_diag::WifiSecurity::Open, ..a.clone() }], &[]),
            safe,
        );
        for invalid_bssid in ["--", "00:00:00:00:00:00", "FF:FF:FF:FF:FF:FF", "03:00:00:00:00:01"] {
            let invalid = [ap("A", invalid_bssid)];
            assert_eq!(WifiOrigin::ap(&invalid[0], &invalid).resolve(&invalid, &[]), safe);
        }
        let mut full = (0..16).map(|i| ap("same name", &format!("02:00:00:00:01:{i:02X}"))).collect::<Vec<_>>();
        full.push(a.clone());
        assert_eq!(wifi_ap_rows(&full, false).len(), 17);
        assert_eq!(origin.resolve(&full, &[]), wifi_row(&wifi_ap_key(16, &a.bssid)));
        assert_eq!(origin.ap_index(&full), Some(16));
        full[15].in_use = true;
        let sorted = wifi_ap_rows(&full, true);
        assert_eq!(sorted[0].0, 15);
        assert_eq!(sorted.last().unwrap().0, 16);
        let prev = wifi_inventory(&full, &[]);
        let old_id = wifi_row(&wifi_ap_key(16, &a.bssid));
        let mut modified = full.clone();
        modified[16].security = net_diag::WifiSecurity::Open;
        // Same render key after a security change must not inherit the
        // old pointer press, even if the new row is still uniquely identifiable.
        let replacement_origin = WifiOrigin::ap(&modified[16], &modified);
        assert!(!wifi_pressed_matches(Some(&prev), old_id, &replacement_origin));
        assert_eq!(wifi_refreshed_focus(old_id, &prev, &modified, &[]), Some(safe));
        assert!(wifi_pressed_matches(Some(&prev), old_id, &origin));
        full.swap(0, 16);
        assert_eq!(wifi_refreshed_focus(old_id, &prev, &full, &[]), Some(wifi_row(&wifi_ap_key(0, &a.bssid))));
        assert!(!wifi_pressed_matches(Some(&prev), old_id, &WifiOrigin::ap(&full[16], &full)));
        full[0].security = net_diag::WifiSecurity::Open;
        assert_eq!(wifi_refreshed_focus(old_id, &prev, &full, &[]), Some(safe));
        assert_eq!(origin.ap_index(&full), None);

        let profile = |uuid: &str| net_diag::SavedWifiNetwork { name: "same label".into(), uuid: uuid.into(), active: false };
        let a = profile("00000000-0000-4000-8000-000000000001");
        let b = profile("00000000-0000-4000-8000-000000000002");
        let origin = WifiOrigin::forget(&a.uuid, &[a.clone(), b.clone()]);
        assert_eq!(
            origin.resolve(&[], &[b.clone(), a.clone()]),
            wifi_row(&wifi_saved_forget_key(1, &a.uuid)),
        );
        assert_eq!(origin.resolve(&[], std::slice::from_ref(&b)), safe);
        assert_eq!(origin.resolve(&[], &[a.clone(), a.clone()]), safe);
        let invalid = [profile("not-a-connection-uuid")];
        assert_eq!(WifiOrigin::forget(&invalid[0].uuid, &invalid).resolve(&[], &invalid), safe);
        let mut full = (0..12).map(|i| profile(&format!("00000000-0000-4000-8000-000000001{i:03}"))).collect::<Vec<_>>();
        full.push(a.clone());
        assert_eq!(wifi_saved_rows(&full).count(), 13);
        assert_eq!(origin.profile_index(&full), Some(12));
        let forget = wifi_row(&wifi_saved_forget_key(12, &a.uuid));
        let connect = wifi_row(&wifi_saved_connect_key(12, &a.uuid));
        let reconnect = WifiOrigin::reconnect(&a.uuid, &full);
        assert_eq!(origin.resolve(&[], &full), forget);
        assert_eq!(reconnect.resolve(&[], &full), connect);
        let prev = wifi_inventory(&[], &full);
        full.swap(0, 12);
        assert_eq!(wifi_refreshed_focus(forget, &prev, &[], &full), Some(wifi_row(&wifi_saved_forget_key(0, &a.uuid))));
        assert_eq!(wifi_refreshed_focus(connect, &prev, &[], &full), Some(wifi_row(&wifi_saved_connect_key(0, &a.uuid))));
        full[0].active = true;
        assert_eq!(wifi_refreshed_focus(connect, &prev, &[], &full), Some(safe));
        full.push(a);
        assert_eq!(origin.resolve(&[], &full), safe);
        assert_eq!(origin.profile_index(&full), None);
    }

    #[test]
    fn w52_wifi_forget_persistent_profile_lifetime_never_borrows_a_same_name_row() {
        use default_network_details::Wifi;
        for link in [Wifi::Unknown, Wifi::Connecting, Wifi::Unavailable] {
            assert!(!wifi_forget_link_authorized(link));
        }
        for link in [Wifi::Connected, Wifi::Disconnected, Wifi::Blocked] {
            assert!(wifi_forget_link_authorized(link));
        }
        let a = net_diag::SavedWifiNetwork { name: "synthetic duplicate".into(),
            uuid: "abcdef00-0000-4000-8000-000000000001".into(), active: false };
        let b = net_diag::SavedWifiNetwork {
            uuid: "abcdef00-0000-4000-8000-000000000002".into(), ..a.clone() };
        let origin = WifiOrigin::forget(&a.uuid, &[a.clone(), b.clone()]);
        let evidence = wifi_forget_evidence(&origin, &[a.clone(), b.clone()], true, 10, None).unwrap();
        assert_eq!(wifi_forget_evidence(&origin, &[b.clone(), a.clone()], true, 10, None), Some(evidence));
        let upper = net_diag::SavedWifiNetwork { uuid: a.uuid.to_ascii_uppercase(), ..a.clone() };
        assert_eq!(wifi_forget_evidence(&origin, &[upper], true, 10, None), Some(evidence));
        let renamed = net_diag::SavedWifiNetwork { name: "new label".into(), ..a.clone() };
        let active = net_diag::SavedWifiNetwork { active: true, ..a.clone() };
        for rows in [vec![b.clone()], vec![renamed], vec![active.clone()], vec![a.clone(), a.clone()]] {
            assert_eq!(wifi_forget_evidence(&origin, &rows, true, 10, None), None);
        }
        assert_eq!(wifi_forget_evidence(&origin, &[a.clone()], false, 10, None), None);
        assert_ne!(wifi_forget_evidence(&origin, &[a.clone()], true, 11, None), Some(evidence));
        let active_origin = WifiOrigin::forget(&active.uuid, &[active.clone(), b.clone()]);
        let live = [active.clone(), b.clone()];
        let lease = wifi_forget_evidence(&active_origin, &live, true, 10, Some(21)).unwrap();
        assert_eq!(wifi_forget_evidence(&active_origin, &live, true, 10, None), None);
        assert_ne!(wifi_forget_evidence(&active_origin, &live, true, 10, Some(22)), Some(lease));
        assert_eq!(wifi_forget_evidence(&active_origin, &[a], true, 10, Some(21)), None);
        let other_active = net_diag::SavedWifiNetwork { active: true, ..b };
        assert_eq!(wifi_forget_evidence(&active_origin, &[active, other_active], true, 10, Some(21)), None);
    }

    #[test]
    fn w52_wifi_forget_presented_press_cannot_resurrect_after_observed_drift() {
        let a = net_diag::SavedWifiNetwork { name: "synthetic duplicate".into(),
            uuid: "abcdef00-0000-4000-8000-000000000001".into(), active: true };
        let b = net_diag::SavedWifiNetwork {
            uuid: "abcdef00-0000-4000-8000-000000000002".into(), active: false, ..a.clone() };
        let rows = wifi_inventory(&[], &[a.clone(), b.clone()]);
        let reordered = wifi_inventory(&[], &[b.clone(), a.clone()]);
        let id = wifi_row(&wifi_saved_forget_key(0, &a.uuid));
        let profiles = [a, b];
        let origin = WifiOrigin::forget(&profiles[0].uuid, &profiles);
        let scope = wifi_synthetic_visit();
        let actions = WifiVisitActions { forget_epoch: Some(10), forget_active_ticket: Some(21), ..Default::default() };
        let evidence = WifiForgetEvidence { epoch: 10, active_ticket: Some(21) };
        let mut inventory = WifiVisitInventory {
            scope, rows: rows.clone(), prior_rows: rows.clone(), prior_frame: Some(6),
            pressed: Some(rows.clone()), pressed_frame: Some(6), action_frame: 7,
            actions, prior_actions: actions, pressed_actions: actions, connected_press_current: false,
        };
        for pointer in [false, true] {
            assert!(wifi_forget_presented(&inventory, scope, pointer, id, &origin, evidence));
            assert!(!wifi_forget_presented(&inventory, RadioSettingsVisit { login_epoch: 1, ..scope },
                pointer, id, &origin, evidence));
        }
        inventory.prior_frame = Some(4);
        assert!(!wifi_forget_presented(&inventory, scope, false, id, &origin, evidence));
        inventory.prior_frame = Some(6);
        inventory.rows = reordered.clone();
        assert!(!wifi_forget_presented(&inventory, scope, true, id, &origin, evidence));
        for (live, current, continuous) in [
            (&reordered, actions, true),
            (&rows, WifiVisitActions { forget_epoch: Some(11), ..actions }, true),
            (&rows, WifiVisitActions { forget_active_ticket: None, ..actions }, true),
            (&rows, WifiVisitActions { forget_active_ticket: Some(22), ..actions }, true),
            (&rows, actions, false),
        ] {
            let mut pressed = rows.clone();
            retain_wifi_forget_press(&mut pressed, live, actions, current, continuous);
            retain_wifi_forget_press(&mut pressed, &rows, actions, actions, true);
            assert!(!wifi_pressed_matches(Some(&pressed), id, &origin));
        }
        inventory.rows = rows;
        inventory.actions.forget_active_ticket = Some(22);
        assert!(!wifi_forget_presented(&inventory, scope, true, id, &origin, evidence));
    }

    #[test]
    fn w52_wifi_forget_requires_a_fresh_independent_review_contact_or_controller_press() {
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 40.0));
        let shifted = rect.translate(vec2(1.0, 0.0));
        let mut gate = WifiForgetInput::default();
        assert!(!gate.confirm(1, rect, false, true, false, false, false, false, false));
        assert!(!gate.confirm(1, rect, true, true, false, false, false, false, false));
        assert!(!gate.confirm(2, rect, true, true, false, false, false, false, false));
        assert!(gate.confirm(3, rect, true, true, false, false, false, false, false));
        assert!(!gate.confirm(3, rect, true, true, false, false, false, false, false));
        assert!(!gate.confirm(5, rect, true, true, false, false, false, false, false));

        for (release_rect, release_frame, inside, clicked, expected) in [
            (rect, 13, true, true, true), (shifted, 13, true, true, false),
            (rect, 14, true, true, false), (rect, 13, false, true, false),
            (rect, 13, true, false, false),
        ] {
            let mut gate = WifiForgetInput::default();
            assert!(!gate.confirm(10, rect, true, false, false, false, true, true, true));
            assert!(!gate.confirm(11, rect, true, false, false, false, false, true, false));
            assert!(!gate.confirm(12, rect, true, false, true, true, false, true, false));
            assert_eq!(gate.confirm(release_frame, release_rect, true, false,
                false, false, true, inside, clicked), expected);
            assert!(!gate.confirm(release_frame, release_rect, true, false,
                false, false, true, inside, clicked));
        }
    }

    #[test]
    fn m29yr_connected_card_old_release_cannot_become_a_connect_gesture() {
        let scope = wifi_synthetic_visit();
        let ap = net_diag::WifiNetwork { ssid: "same-name-fixture".into(), bssid: "02:00:00:00:00:17".into(),
            security: net_diag::WifiSecurity::Wpa2, signal: None, band: Default::default(),
            in_use: true, saved: false, saved_uuid: None };
        let rows = wifi_inventory(std::slice::from_ref(&ap), &[]);
        let (row, origin) = &rows[0];
        let actions = WifiVisitActions { connected_card: Some(ConnectedWifiCard {
            row: *row, scan_epoch: 6, association: Some(12),
        }), ..Default::default() };
        // A and pointer release both carry the actual previous row and proof.
        let mut inv = WifiVisitInventory {
            scope, rows: rows.clone(), prior_rows: rows.clone(), prior_frame: Some(7),
            pressed: Some(rows.clone()), pressed_frame: Some(7), action_frame: 8,
            actions, prior_actions: actions, pressed_actions: actions, connected_press_current: true,
        };
        for pointer in [false, true] {
            assert_eq!(connected_wifi_gesture(&inv, scope, pointer, *row, origin, true), ConnectedWifiGesture::Open(12));
            assert_eq!(connected_wifi_gesture(&inv, scope, pointer, *row, origin, false), ConnectedWifiGesture::Stale);
        }
        inv.connected_press_current = false;
        assert_eq!(connected_wifi_gesture(&inv, scope, true, *row, origin, true), ConnectedWifiGesture::Stale);
        inv.prior_frame = Some(6);
        assert_eq!(connected_wifi_gesture(&inv, scope, false, *row, origin, true), ConnectedWifiGesture::Stale);
        inv.prior_actions = WifiVisitActions::default();
        assert_eq!(connected_wifi_gesture(&inv, scope, false, *row, origin, false), ConnectedWifiGesture::Other);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m29yr_connected_wifi_card_opens_readonly_details_and_restores_origin() {
        use crate::bigpicture::system::SystemMonitor;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(660.0, 420.0));
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || for scale in [1.0, 1.5] {
                let mut bp = BigPicture::default();
                bp.system = SystemMonitor::offline_test_monitor();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.open(Page::Settings, 1.0);
                bp.settings.section = INTERNET;
                let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, ..wifi_synthetic_visit() };
                let ssid = "合成 Étage-012345678测试网".to_owned();
                assert_eq!(ssid.len(), 32, "full byte-length SSID fixture");
                let a = net_diag::WifiNetwork { ssid: ssid.clone(), bssid: "02:00:00:00:00:12".into(),
                    security: net_diag::WifiSecurity::Wpa2, signal: Some(75), band: Default::default(),
                    in_use: true, saved: false, saved_uuid: None };
                let b = net_diag::WifiNetwork { bssid: "02:00:00:00:00:34".into(), in_use: false, ..a.clone() };
                let scan_ab = [a.clone(), b.clone()];
                let scan_ba = [b.clone(), a.clone()];
                let origin = WifiOrigin::ap(&a, &scan_ab);
                let old_row = wifi_row(&wifi_ap_key(0, &a.bssid));
                let moved_row = wifi_row(&wifi_ap_key(1, &a.bssid));
                let observe = |bp: &mut BigPicture, scan: &[net_diag::WifiNetwork], peer, activation| {
                    bp.sys_status = bp.system.seed_offline_connected_card(scan.to_vec(), peer, activation);
                    assert_eq!(bp.sys_status.controls.wifi_disconnect_ticket(), None, "SSH write guard preserved");
                };
                observe(&mut bp, &scan_ab, Some(&a.bssid), 6);

                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, (100.0 * scale) as u8);
                let mut textures = crate::test_textures::FrameTextures::default();
                let bounds = Rect::from_min_size(pos2(180.0, 76.0), vec2(245.0, 70.0 * scale));
                let center = bounds.center();
                let mut frame = |bp: &mut BigPicture, row, confirm, pointer: Option<bool>| {
                    let events = pointer.map_or_else(Vec::new, |pressed| vec![egui::Event::PointerMoved(center),
                        egui::Event::PointerButton { pos: center, button: egui::PointerButton::Primary,
                            pressed, modifiers: egui::Modifiers::NONE }]);
                    let mut activated = false;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, focused: true,
                        ..Default::default() }, |ui| {
                        bp.focus.begin(ui, None, confirm);
                        apply_network_transition_focus(bp);
                        restore_connected_wifi_return(bp, scope, true);
                        reconcile_wifi_inventory(bp, ui.ctx(), scope);
                        ui.painter().with_clip_rect(bounds).text(bounds.left_center(), Align2::LEFT_CENTER,
                            steam_wifi_card_title(&ssid, None), w::font(18.0 * scale), egui::Color32::WHITE);
                        let hit = bp.focus.item(ui, row, bounds, bounds, Place::Page);
                        if hit.activated {
                            let connected = origin.confirmed_active(&bp.sys_status.controls.wifi_networks);
                            assert!(activate_connected_wifi_card(bp, ui.ctx(), scope, row, &origin, connected));
                            activated = true;
                        }
                    });
                    textures.finish(&mut out);
                    assert!(bp.settings.wifi_modal.is_none(), "no password modal or write");
                    assert!(!bp.system.queued_network_reads().2, "fake worker saw no Wi-Fi action");
                    activated
                };

                // Paint, press A from the previous frame, and use the same
                // B-close implementation as the ordinary Network Details entry.
                bp.focus.current = Some(old_row);
                bp.scroller("rows").pos = 31.0;
                bp.scroller("rows").target = 48.0;
                assert!(!frame(&mut bp, old_row, false, None));
                assert!(frame(&mut bp, old_row, true, None));
                assert!(network_details_open(&bp));
                assert!(bp.settings.network_details.has_connected_origin());
                apply_network_transition_focus(&mut bp);
                assert_eq!(bp.focus.current, Some(network_details::back_id()));
                observe(&mut bp, &scan_ba, Some(&a.bssid), 6);
                assert!(close_network_details(&mut bp));
                assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (31.0, 48.0));
                assert!(!frame(&mut bp, moved_row, true, None), "closing cannot reopen");
                assert_eq!(bp.focus.current, Some(moved_row), "return to the exact AP after row reordering");
                assert!(bp.focus.moved);

                // A true down/up on the restored card also opens read-only.
                assert!(!frame(&mut bp, moved_row, false, Some(true)));
                assert!(frame(&mut bp, moved_row, false, Some(false)));
                assert!(network_details_open(&bp));
                let scan_roamed = [net_diag::WifiNetwork { in_use: true, ..b.clone() },
                    net_diag::WifiNetwork { in_use: false, ..a.clone() }];
                observe(&mut bp, &scan_roamed, Some(&b.bssid), 7);
                assert!(close_network_details(&mut bp));
                assert!(!frame(&mut bp, moved_row, false, None));
                assert_eq!(bp.focus.current, Some(network_details::entry_id()), "same SSID is not the original AP");

                // Lose the proof mid-hold and restore the original AP. The
                // old pointer chain must stay retired, not activate or join.
                observe(&mut bp, &scan_ba, Some(&a.bssid), 8);
                assert!(!frame(&mut bp, moved_row, false, None));
                assert!(!frame(&mut bp, moved_row, false, Some(true)));
                observe(&mut bp, &scan_ba, None, 8);
                assert!(!frame(&mut bp, moved_row, false, None));
                observe(&mut bp, &scan_ba, Some(&a.bssid), 8);
                assert!(frame(&mut bp, moved_row, false, Some(false)), "stale tap reached the guard");
                assert!(!network_details_open(&bp));
                assert_eq!(bp.focus.current, Some(network_details::entry_id()));

                // Now a new A can enter; the logical visit owns the return,
                // including account/login and viewport in the real scope.
                bp.focus.current = Some(moved_row);
                assert!(frame(&mut bp, moved_row, true, None));
                assert!(close_network_details(&mut bp));
                apply_network_transition_focus(&mut bp);
                restore_connected_wifi_return(&mut bp, RadioSettingsVisit { login_epoch: 23, ..scope }, true);
                assert_eq!(bp.focus.current, Some(network_details::entry_id()));
            });
        }
    }

    #[test]
    fn w52_wifi_gesture_rejects_a_retry_or_disconnect_replaced_since_press() {
        let scope = wifi_synthetic_visit();
        let earlier = WifiVisitActions { retry: Some(11), disconnect: Some(21), ..Default::default() };
        let refreshed = WifiVisitActions { retry: Some(12), disconnect: Some(22), ..Default::default() };
        let mut inventory = WifiVisitInventory {
            scope, rows: Vec::new(), prior_rows: Vec::new(), prior_frame: Some(6), pressed: None, pressed_frame: Some(6), action_frame: 7,
            actions: refreshed, prior_actions: earlier, pressed_actions: earlier, connected_press_current: false,
        };
        for pointer in [false, true] {
            assert_eq!(wifi_gesture_ticket(&inventory, scope, pointer, |a| a.retry), None);
            assert_eq!(wifi_gesture_ticket(&inventory, scope, pointer, |a| a.disconnect), None);
        }
        inventory.prior_actions = refreshed;
        assert_eq!(wifi_gesture_ticket(&inventory, scope, false, |a| a.retry), Some(12));
        assert_eq!(wifi_gesture_ticket(&inventory, scope, true, |a| a.retry), None);
        inventory.pressed_actions = refreshed;
        assert_eq!(wifi_gesture_ticket(&inventory, scope, true, |a| a.disconnect), Some(22));
        assert_eq!(wifi_gesture_ticket(&inventory, RadioSettingsVisit {
            page_epoch: scope.page_epoch.wrapping_add(1), ..scope
        }, true, |a| a.disconnect), None);
    }

    #[test]
    fn w50_wifi_release_reads_actual_viewport_inventory_without_context_reentry() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let ap=net_diag::WifiNetwork {
            ssid:"synthetic".into(),bssid:"02:00:00:00:00:AA".into(),
            security:net_diag::WifiSecurity::Wpa2,signal:None,band:Default::default(),
            in_use:false,saved:false,saved_uuid:None,
        };
        let rows=wifi_inventory(std::slice::from_ref(&ap),&[]);
        let id=rows[0].0;
        let origin=rows[0].1.clone();
        let replacement=net_diag::WifiNetwork {security:net_diag::WifiSecurity::Open,..ap.clone()};
        let changed=WifiOrigin::ap(&replacement,std::slice::from_ref(&replacement));
        let scope=RadioSettingsVisit {page_epoch:9,viewport:egui::ViewportId::ROOT,
            owner:Some(41),login_epoch:7,online:true};
        let pos=pos2(20.0,20.0);
        let input=|pressed|egui::RawInput {
            focused:true,events:vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton {
                pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE
            }],..Default::default()
        };
        // Non-release input retains the old controller/non-pointer behavior.
        let mut out=ctx.run_ui(input(true),|ui|{
            let ctx=ui.ctx();
            assert!(!ctx.input(|i|i.pointer.primary_released()));
            assert!(wifi_pointer_target(ctx,id,&origin));
            let key=wifi_inventory_key(ctx);
            assert_eq!(key,Id::unique(("bp-wifi-visit-inventory",egui::ViewportId::ROOT)));
            let frame=ctx.cumulative_frame_nr();
            let snapshot=WifiVisitInventory{scope,rows:rows.clone(),prior_rows:rows.clone(),prior_frame:frame.checked_sub(1),pressed:Some(rows.clone()),
                pressed_frame:Some(frame), action_frame: frame, actions: WifiVisitActions::default(),
                prior_actions: WifiVisitActions::default(), pressed_actions: WifiVisitActions::default(),
                connected_press_current: false};
            ctx.data_mut(|d|d.insert_temp(key,snapshot));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(input(false),|ui|{
            let ctx=ui.ctx();
            assert!(ctx.input(|i|i.pointer.primary_released()));
            // Invoke the real release path; the synthetic inventory contains
            // no account files, scanning or backend calls.
            let key=wifi_inventory_key(ctx);
            assert!(wifi_pointer_target(ctx,id,&origin));
            assert!(!wifi_pointer_target(ctx,id,&changed));
            assert!(!wifi_pointer_target(ctx,Id::new("unrelated"),&origin));
            assert!(!wifi_pointer_target(ctx,id,&WifiOrigin::Scan));
            let mut ambiguous=rows.clone();
            ambiguous.extend(rows.clone());
            let frame=ctx.cumulative_frame_nr();
            ctx.data_mut(|d|d.insert_temp(key,WifiVisitInventory {
                scope,rows:rows.clone(),prior_rows:rows.clone(),prior_frame:frame.checked_sub(1),pressed:Some(ambiguous),pressed_frame:Some(frame),
                action_frame: frame, actions: WifiVisitActions::default(),
                prior_actions: WifiVisitActions::default(), pressed_actions: WifiVisitActions::default(),
                connected_press_current: false,
            }));
            assert!(!wifi_pointer_target(ctx,id,&origin));
            ctx.data_mut(|d|d.remove::<WifiVisitInventory>(key));
            assert!(!wifi_pointer_target(ctx,id,&origin));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(wifi_pointer_target(ui.ctx(),id,&origin));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn wifi_offscreen_last_rows_reveal_before_a_and_use_exact_identity() {
        use super::super::dropdowns::{W21BodyActivation, W21BodyInput};
        let scan = (0..17).map(|i| net_diag::WifiNetwork {
            ssid: "same name".into(), bssid: format!("02:00:00:00:02:{i:02X}"),
            security: net_diag::WifiSecurity::Wpa2, signal: None, band: Default::default(),
            in_use: false, saved: false, saved_uuid: None,
        }).collect::<Vec<_>>();
        let profiles = (0..13).map(|i| net_diag::SavedWifiNetwork {
            name: "same name".into(), uuid: format!("00000000-0000-4000-8000-000000002{i:03}"), active: false,
        }).collect::<Vec<_>>();
        let rows = wifi_inventory(&scan, &profiles);
        assert_eq!(rows.len(), 43);
        for (id, expected) in [
            (wifi_row(&wifi_ap_key(16, &scan[16].bssid)), WifiOrigin::ap(&scan[16], &scan)),
            (wifi_row(&wifi_saved_connect_key(12, &profiles[12].uuid)), WifiOrigin::reconnect(&profiles[12].uuid, &profiles)),
            (wifi_row(&wifi_saved_forget_key(12, &profiles[12].uuid)), WifiOrigin::forget(&profiles[12].uuid, &profiles)),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let clip = Rect::from_min_size(pos2(0.,0.), vec2(200.,120.));
            let row = Rect::from_min_size(pos2(0.,640.), vec2(200.,40.));
            let mut focus = Focus::default();
            focus.redirect_direction(id);
            let mut scroller = crate::bigpicture::focus::Scroller::default();
            let mut actions = 0;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                focus.begin(ui, None, true);
                let body = W21BodyInput { native: true, active: true, scrolling: false,
                    direction: None, clip, reveal: std::cell::Cell::new(None) };
                let hit = body.focus_item(&mut focus, ui, id, row, clip);
                if body.activate(ui, id, &hit, row, None) == W21BodyActivation::Confirm { actions += 1; }
                assert_eq!(body.reveal.get(), Some((id,row)));
                scroller.reveal(row.top(), row.bottom(), clip.height(), 0.);
                scroller.clamp(680., clip.height());
            });
            textures.finish(&mut out);
            assert_eq!(actions, 0);
            let visible = row.translate(vec2(0., -scroller.target));
            assert!(clip.contains_rect(visible));
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                focus.begin(ui, None, true);
                let body = W21BodyInput { native: true, active: true, scrolling: false,
                    direction: None, clip, reveal: std::cell::Cell::new(None) };
                let hit = body.focus_item(&mut focus, ui, id, visible, clip);
                if body.activate(ui, id, &hit, visible, None) == W21BodyActivation::Confirm {
                    assert!(wifi_pressed_matches(Some(&rows), id, &expected));
                    actions += 1; // Synthetic counter; never invoke any network backend.
                }
            });
            textures.finish(&mut out);
            assert_eq!(actions, 1);
        }
    }

    #[test]
    fn wifi_forget_back_uses_scan_when_the_profile_is_missing() {
        let mut bp = BigPicture::default();
        let saved = [net_diag::SavedWifiNetwork {
            name: "fixture".into(),
            uuid: "00000000-0000-4000-8000-000000000001".into(),
            active: false,
        }];
        bp.settings.wifi_modal = Some(WifiModalState::ForgetConfirm {
            origin: WifiOrigin::forget(&saved[0].uuid, &saved),
            scope: wifi_synthetic_visit(),
            evidence: WifiForgetEvidence { epoch: 1, active_ticket: None },
            input: WifiForgetInput::default(),
            focus_confirm: true,
        });
        bp.focus.current = Some(Id::unique("bp-set-wifi-forget-confirm"));
        bp.settings.last_row_index = Some(19);

        assert!(wifi_back(&mut bp));
        let scan = Some(wifi_row("net-wifi-scan"));
        assert!(bp.settings.wifi_modal.is_none());
        assert_eq!(bp.focus.current, scan);
        assert_eq!(bp.preferred, scan);
        assert_eq!(bp.settings.last_focus, scan);
        assert_eq!(bp.settings.last_row_index, None);
        assert!(!wifi_back(&mut bp));
    }

    #[test]
    fn keyboard_y_space_then_reveal_then_return_to_network() {
        let origin = wifi_row("net-wifi-scan");
        let mut bp = BigPicture::default();
        let mut secret = String::from("test");
        bp.osk.caret = secret.len();
        let (space, toggle) = wifi_y_route(true, true);
        assert!(space && !toggle);
        let edit = crate::bigpicture::osk::apply_overlay_action(&mut bp.osk, &mut secret,
            crate::bigpicture::osk::OverlayAction::Char(' '), None, false);
        assert!(edit.changed); assert_eq!(secret, "test ");
        bp.settings.wifi_modal = Some(WifiModalState::Connect { ssid: "fixture".into(),
            security: net_diag::WifiSecurity::Wpa2, psk: secret, hidden: false, active_field: 1,
            osk_open: true, open_network: false, origin: WifiOrigin::Scan, scope: wifi_synthetic_visit(), scan_epoch: None, manual_retry: None, submitted_at: None, show_psk: false, error: None });
        assert!(wifi_back(&mut bp));
        let Some(WifiModalState::Connect { psk, osk_open, show_psk, .. }) = &mut bp.settings.wifi_modal else { panic!() };
        assert!(!*osk_open && !*show_psk);
        let (space, toggle) = wifi_y_route(*osk_open, true);
        assert!(!space && toggle);
        *show_psk ^= toggle;
        assert!(*show_psk); assert_eq!(psk.as_str(), "test ");
        assert!(wifi_back(&mut bp));
        assert!(bp.settings.wifi_modal.is_none());
        assert_eq!(bp.focus.current, Some(origin));
    }

    fn wifi_synthetic_visit() -> RadioSettingsVisit {
        RadioSettingsVisit { page_epoch: 0, viewport: egui::ViewportId::ROOT,
            owner: None, login_epoch: 0, online: false }
    }

    #[test]
    fn w45_wifi_confirm_details_do_not_borrow_same_ssid_signal_and_long_heading_clears_fields() {
        let a = net_diag::WifiNetwork {
            ssid: "Synthetic duplicate".into(), bssid: "02:00:00:00:00:11".into(),
            security: net_diag::WifiSecurity::Wpa2, signal: Some(17), band: net_diag::WifiBand::Ghz5,
            in_use: false, saved: false, saved_uuid: None,
        };
        let b = net_diag::WifiNetwork { bssid: "02:00:00:00:00:12".into(), signal: Some(91),
            band: net_diag::WifiBand::Ghz24, ..a.clone() };
        let origin = WifiOrigin::ap(&a, &[a.clone(), b.clone()]);
        let detail = wifi_confirm_ap_detail(&origin, &[b.clone(), a.clone()]).unwrap();
        assert!(detail.contains("17%") && detail.contains("5 GHz"));
        assert!(!detail.contains("91%") && !detail.contains("2.4 GHz"));
        assert_eq!(wifi_confirm_ap_detail(&origin, &[b, a.clone(), a]), None);
        for s in [1.0, 1.25, 1.5] {
            let title = 72.0 * s;
            let detail = 18.0 * s;
            let field = wifi_confirm_field_top(s, title, Some(detail));
            assert!(field >= 18.0 * s + title + 4.0 * s + detail + 10.0 * s);
            assert_eq!(wifi_confirm_field_top(s, 22.0 * s, None), 62.0 * s);
        }
    }

    #[test]
    fn m44i_wifi_editor_avoids_the_painted_keyboard_and_shows_current_feedback() {
        use crate::bigpicture::{osk, osk_prefs::{OskPositionMode as Dock, OskPreferences}};
        for s in [1.0_f32, 1.5] {
            for (mode, lower_field, expect_top) in [(Dock::DockTop, false, true), (Dock::DockBottom, true, false),
                (Dock::AutoAvoidFocus, false, false), (Dock::AutoAvoidFocus, true, true)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut state = osk::OskState::default();
                state.apply_preferences(OskPreferences { position: mode, ..Default::default() });
                state.nav_sounds = false;
                state.hover_haptics = false;
                state.instant_menus = true;
                let screen = Rect::from_min_size(pos2(0., 0.), vec2(640., 360.));
                let theme = ::ui::Theme::default();
                for (n, field) in [0_u8, 0, 1].into_iter().enumerate() {
                    let (value, hint) = if field == 0 { ("Fictional-WLAN".to_owned(), "SSID") }
                        else { (wifi_mask("synthetic-fixture", false), "Password") };
                    state.sync_target(wifi_field(field), &value);
                    state.field_rect = Some(Rect::from_center_size(pos2(320., if lower_field { 245. } else { 95. }), vec2(300.,42.)));
                    let now = 1. + n as f64 * 0.32;
                    let mut sample = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                        time: Some(now), ..Default::default() }, |ui| {
                        let _ = osk::draw_overlay(&mut state, ui, &theme, s, screen, now, "Connect", Default::default());
                        let panel = osk::painted_keyboard_rect(ui.ctx());
                        let boxes = wifi_paint_editor(ui, &state, &theme, now, s, CornerRadius::same(4),
                            theme.surface, &value, hint, Some("Synthetic retry"));
                        sample = panel.zip(boxes);
                    });
                    textures.finish(&mut out);
                    if n == 0 { continue; } // First real Area registration; assert both subsequent paint passes.
                    let (keyboard, (edit, feedback)) = sample.expect("this pass painted both the keyboard and the Wi-Fi form");
                    let feedback = feedback.unwrap();
                    assert_eq!(keyboard.center().y < screen.center().y, expect_top);
                    for (rect, wanted) in [(edit, value.as_str()), (feedback, "Synthetic retry")] {
                        assert!(screen.contains_rect(rect) && rect.is_positive() && !rect.intersect(keyboard).is_positive());
                        assert!(out.shapes.iter().any(|clipped| {
                            let egui::Shape::Text(t) = &clipped.shape else { return false };
                            let ink = t.galley.rect.translate(t.pos.to_vec2());
                            t.galley.text() == wanted && rect.expand(1.0).contains_rect(ink)
                                && clipped.clip_rect.expand(1.0).contains_rect(ink)
                        }), "the current field or its inline feedback was not actually painted inside its band");
                    }
                    assert!(!out.shapes.iter().any(|c| matches!(&c.shape, egui::Shape::Text(t)
                        if t.galley.text() == "synthetic-fixture")));
                }
            }
        }
    }

    #[test]
    fn m44i_wifi_open_retires_draft_hits_and_accepts_only_explicit_connect() {
        use crate::bigpicture::osk::OverlayAction;
        use egui::{Event, Key, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut psk = "synthetic-draft".to_owned();
        let mut ssid = "Fictional".to_owned();
        let (mut open, mut revealed, mut active, mut editing, mut error) = (false, true, 1, false, Some(t!("Enter a password or select an open network.").to_owned()));
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(640., 360.));
        let card = Rect::from_min_size(pos2(20., 2.), vec2(600.,350.));
        let row = Rect::from_min_size(pos2(44.,126.), vec2(552.,46.));
        let switch = Id::unique("wifi-hidden-open");
        let reveal = Id::unique("wifi-show-password");
        let submit = Id::unique("wifi-submit");
        let mut requests = Vec::new();
        let frame = |textures: &mut crate::test_textures::FrameTextures, requests: &mut Vec<_>, bp: &mut BigPicture, open: &mut bool, psk: &mut String, revealed: &mut bool,
            active: &mut u8, editing: &mut bool, error: &mut Option<String>, dest, dir, a, x, events: Vec<Event>| {
            if let Some(id) = dest { bp.focus.current = Some(id); }
            let mut command = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, events,
                ..Default::default() }, |ui| {
                bp.focus.begin(ui, dir, a);
                command |= wifi_join_controls(bp, ui, row, card, 1., &::ui::Theme::default(), 1.,
                    CornerRadius::same(4), Color32::WHITE, true, x, false, WifiJoinControls {
                        hidden: true, open, password: psk, revealed, active, editing, error,
                    });
                bp.focus.end(&[switch], submit);
            });
            textures.finish(&mut out);
            if command {
                let (mode, requires) = wifi_join_security(net_diag::WifiSecurity::Wpa2, true, *open);
                requests.push((mode, requires.then(|| psk.clone())));
            }
        };
        macro_rules! step { ($id:expr,$dir:expr,$a:expr,$x:expr,$events:expr) => {
            frame(&mut textures, &mut requests, &mut bp, &mut open, &mut psk, &mut revealed, &mut active, &mut editing, &mut error,
                $id,$dir,$a,$x,$events)
        } }
        step!(Some(wifi_field(1)),None,false,false,vec![]);
        let stale = crate::test_textures::last_pass_widget(&ctx, wifi_field(1)).unwrap().rect.center();
        assert!(crate::test_textures::last_pass_widget(&ctx, reveal).is_some());
        step!(Some(switch),None,true,false,vec![]);
        assert!(open && psk.is_empty() && !revealed && !editing && error.is_none() && active == 0);
        assert!(crate::test_textures::last_pass_widget(&ctx, wifi_field(1)).is_none());
        assert!(crate::test_textures::last_pass_widget(&ctx, reveal).is_none());
        for id in [wifi_field(1), reveal] {
            step!(Some(id),None,true,true,vec![]);
            assert!(open && !editing && !revealed && psk.is_empty());
        }
        step!(Some(switch),Some(crate::bigpicture::focus::Dir::Left),false,false,vec![]);
        for pressed in [true,false] {
            step!(None,None,false,false,vec![Event::PointerMoved(stale), Event::PointerButton {
                pos: stale, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
        }
        assert!(!editing && open && psk.is_empty());
        // The real physical and virtual paths may continue editing SSID, but
        // neither Tab direction may open the retired destination.
        let tab = Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, events: vec![
            tab, Event::Text("A".into())], ..Default::default() }, |ui| {
            wifi_edit_physical(&mut bp.osk, ui.ctx(), true, open, &mut active, &mut ssid, &mut psk);
        });
        textures.finish(&mut out);
        assert_eq!((active,ssid.as_str(),psk.as_str()), (0,"FictionalA",""));
        for action in [OverlayAction::Tab, OverlayAction::BackTab, OverlayAction::Char('B')] {
            wifi_edit_action(&mut bp.osk, true, open, &mut active, &mut ssid, &mut psk, action);
        }
        assert_eq!((active,ssid.as_str(),psk.as_str()), (0,"FictionalAB",""));
        // Send only to the mock sink above, never the system backend.
        step!(Some(submit),None,true,false,vec![]);
        step!(None,None,false,false,vec![]);
        step!(Some(switch),None,true,false,vec![]);
        assert!(!open && !revealed && !editing && active == 1 && psk.is_empty());
        assert!(crate::test_textures::last_pass_widget(&ctx, wifi_field(1)).is_some());
        assert!(crate::test_textures::last_pass_widget(&ctx, reveal).is_some());
        assert_eq!(requests, [(net_diag::WifiSecurity::Open,None)]);

        assert_eq!(active, 1); // Switching back to protected owns a fresh, empty Password field.
        wifi_edit_action(&mut bp.osk, true, open, &mut active, &mut ssid, &mut psk, OverlayAction::Char('N'));
        assert_eq!((active,ssid.as_str(),psk.as_str()), (1,"FictionalAB","N"));
        assert_ne!(wifi_mask(&psk, revealed), psk);
        bp.settings.wifi_modal = Some(WifiModalState::Connect { ssid, security: net_diag::WifiSecurity::Wpa2,
            psk, hidden: true, active_field: 1, osk_open: true, open_network: false, origin: WifiOrigin::Hidden,
            scope: wifi_synthetic_visit(), scan_epoch: None, manual_retry: None, submitted_at: None, show_psk: false, error: None });
        assert!(wifi_back(&mut bp));
        assert!(matches!(bp.settings.wifi_modal, Some(WifiModalState::Connect { osk_open: false, .. })));
        assert_eq!(bp.focus.current,Some(wifi_field(1)));
        assert!(wifi_back(&mut bp));
        assert!(bp.settings.wifi_modal.is_none());
        assert_eq!(bp.focus.current,Some(wifi_row("net-wifi-hidden")));
    }

    #[test]
    fn hidden_wifi_mask_retry_and_cancel_keep_target() {
        let raw = "Føø 密";
        assert_eq!(wifi_mask(raw,false).chars().count(), raw.chars().count());
        assert_eq!(wifi_mask(raw,true),raw);
        assert!(!wifi_mask(raw,false).contains('密'));
        for (open,y,expected) in [(true,true,(true,false)), (false,true,(false,true)), (true,false,(false,false))] {
            assert_eq!(wifi_y_route(open,y), expected);
        }
        let mut bp = BigPicture::default();
        let origin = Id::unique(("bp-set-row", INTERNET, "net-wifi-hidden"));
        bp.settings.wifi_modal = Some(WifiModalState::Connect { ssid: "fixture".into(),
            security: net_diag::WifiSecurity::Wpa2, psk: raw.into(), hidden: true, active_field: 1,
            osk_open: false, open_network: false, origin: WifiOrigin::Hidden, scope: wifi_synthetic_visit(), scan_epoch: None, manual_retry: None, submitted_at: None, show_psk: false, error: None });
        wifi_retry_focus(&mut bp,1);
        assert_eq!(bp.focus.current,Some(wifi_field(1)));
        assert_eq!(bp.preferred,Some(wifi_field(1)));
        assert!(wifi_back(&mut bp));
        assert_eq!(bp.focus.current,Some(origin));
        assert!(bp.settings.wifi_modal.is_none());
    }

    #[test]
    fn physical_a_reaches_the_selected_osk_key_once() {
        use crate::bigpicture::osk::{OskInput, OskState, OverlayAction, draw_overlay};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960., 600.));
        let mut state = OskState::default();
        state.nav_sounds = false;
        state.sync_target(wifi_field(1), "");
        state.allow_pinyin(false);
        let key = Id::unique(("bp-osk-k", 2usize, 1usize));
        let mut parent = Focus::default();
        let mut actions = Vec::new();
        // Production drives both the parent A edge and the physical hold
        // state. The visible letter's short press commits on release, not
        // while the overlay is opening or on an unrelated/replayed press.
        for (now, press, held, accumulated) in [
            (1.00, false, false, 0),
            (1.30, false, false, 0),
            (1.34, true, true, 0),
            (1.41, false, false, 1),
            (1.46, false, false, 1),
        ] {
            if now >= 1.30 {
                state.focus.current = Some(key);
            }
            state.set_confirm_down(held);
            let mut once = Some(press);
            let mut run = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default()
            }, |ui| {
                let Some(press) = once.take() else { return };
                parent.begin(ui, None, press);
                let confirm = parent.take_press();
                assert_eq!(confirm, press, "the current parent A edge reaches only the OSK");
                assert!(!parent.take_press());
                actions.extend(draw_overlay(&mut state, ui, &::ui::Theme::default(), 1.0, screen,
                    now, "Done", OskInput { confirm, ..Default::default() }));
                if now >= 1.30 {
                    assert_eq!(state.focus.current, Some(key));
                    let (bounds, _) = state.focus.focused().expect("presented a key");
                    assert!(screen.intersect(ui.clip_rect()).contains_rect(bounds));
                }
            });
            textures.finish(&mut run);
            assert_eq!(actions.len(), accumulated);
        }
        assert_eq!(actions, [OverlayAction::Char('a')]);
    }

    #[test]
    fn w52_bt_pair_progress_geometry_has_one_cancel_and_no_credential_at_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut state = BtPairReviewInput::default();
        let mut armed = true;
        for (frame, (width, expected)) in [(180.0, true), (180.0, false), (230.0, true)].into_iter().enumerate() {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 155.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                let status = "Connexion Bluetooth toujours en cours…";
                let view = bt_pair_review_layout(ui.painter(), screen, 1.5, 1.5,
                    &[(status, 23.0)], "02:00:00:00:00:01", None, false, [Some("Annuler"), None]).unwrap();
                let g = view.geometry;
                let cancel = g.buttons[0].unwrap();
                assert!(screen.contains_rect(cancel) && !cancel.intersects(g.body) && !cancel.intersects(g.address));
                assert!(g.buttons[1].is_none() && g.challenge.is_none() && g.field.is_none());
                assert_eq!(bt_pair_review_transition(&mut bp, &ctx, &mut state, &mut armed,
                    frame == 0, Some(g)), expected);
                assert!(!armed);
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn m30r_bt_scan_confirm_and_pointer_keep_the_displayed_empty_controller() {
        use super::super::dropdowns::{W21BodyActivation, W21BodyInput};
        let stamp = Instant::now();
        let sample = |owner: &str, address: &str| BluetoothProbeSnapshot {
            available: true, sampled_at: Some(stamp),
            adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
            rfkill: bluez_manager::parse_rfkill_list("0: hci0: Bluetooth\n\tSoft blocked: no\n\tHard blocked: no\n"),
            scan_controller: bluez_manager::offline_scan_controller(owner,address),
            ..Default::default()
        };
        let a = sample(":1.100","02:00:00:00:00:01");
        let b = sample(":1.101","02:00:00:00:00:02");
        assert!(a.devices.is_empty() && b.devices.is_empty());
        assert!(a.scan_origin().is_some() && b.scan_origin().is_some());
        let unknown = BluetoothProbeSnapshot { scan_controller: None, ..a.clone() };
        assert!(unknown.scan_origin().is_none());
        for language in [i18n::Lang::SimplifiedChinese,i18n::Lang::English] {
            crate::builtin::with_language(language, || for pct in [100_u8,150] {
                for pointer in [false,true] {
                    let ctx = egui::Context::default();
                    ctx.options_mut(|opts|opts.max_passes=1.try_into().unwrap());
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let screen = Rect::from_min_size(egui::Pos2::ZERO,vec2(480.0,560.0));
                    let height = 48.0 * f32::from(pct) / 100.0;
                    let row = Rect::from_min_size(pos2(26.0,80.0),vec2(400.0,height));
                    let id = Id::unique(("bp-set-row",BLUETOOTH,BT_SCAN_KEY));
                    let mut focus = Focus::default();
                    focus.redirect_direction(id);
                    for fresh_b in [false,true] {
                        let mut activations = 0;
                        let mut accepted = 0;
                        for phase in 0..3 {
                            let events = if pointer {
                                let mut ev = vec![egui::Event::PointerMoved(row.center())];
                                if phase > 0 { ev.push(egui::Event::PointerButton { pos:row.center(),
                                    button:egui::PointerButton::Primary,pressed:phase==1,modifiers:Default::default() }); }
                                ev
                            } else { vec![] };
                            let mut raw = egui::RawInput {screen_rect:Some(screen),events,focused:true,..Default::default()};
                            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(1.42);
                            let mut out = ctx.run_ui(raw,|ui| {
                                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,pct);
                                focus.begin(ui,None,!pointer && phase==2);
                                let body=W21BodyInput{native:true,active:true,scrolling:false,
                                    direction:None,clip:screen,reveal:std::cell::Cell::new(None)};
                                let hit=body.focus_item(&mut focus,ui,id,row,screen);
                                let input=body.activate(ui,id,&hit,row,None);
                                if input!=W21BodyActivation::None {
                                    activations += 1;
                                    let shown = if fresh_b { &b } else { &a };
                                    let live = (stamp,b.clone()); // intentionally identical publication timestamp
                                    accepted += usize::from(current_scan_click(Some(stamp),shown.scan_origin(),Some(&live)).is_some());
                                }
                            });
                            textures.finish(&mut out);
                        }
                        assert_eq!((activations,accepted),(1,usize::from(fresh_b)));
                    }
                }
            });
        }
    }

    #[test]
    fn w53_bt_pair_progress_displays_same_name_identity_at_100_150_scale() {
        const MAC_A: &str = "02:00:00:00:00:01";
        const MAC_B: &str = "02:00:00:00:00:02";
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let at = Instant::now();
        let scope = RadioSettingsVisit {
            page_epoch: 1,
            viewport: egui::ViewportId::ROOT,
            owner: Some(7),
            login_epoch: 2,
            online: true,
        };
        let mut snap = BluetoothProbeSnapshot {
            available: true,
            adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
            devices: vec![
                bluez_manager::BluetoothDeviceInfo {
                    mac: MAC_A.into(),
                    name: "DualSense".into(),
                    kind: bluez_manager::BluetoothDeviceKind::Controller,
                    paired: false,
                    connected: false,
                    rssi: Some(-55),
                    battery_pct: None,
                },
                bluez_manager::BluetoothDeviceInfo {
                    mac: MAC_B.into(),
                    name: "DualSense".into(),
                    kind: bluez_manager::BluetoothDeviceKind::Controller,
                    paired: false,
                    connected: false,
                    rssi: Some(-60),
                    battery_pct: None,
                },
            ],
            witnesses: vec![
                bluez_manager::BtDeviceWitness {
                    owner: ":1.7".into(),
                    adapter: "hci0".into(),
                    adapter_address: "00:11:22:33:44:55".into(),
                    path: "/org/bluez/hci0/dev_02_00_00_00_00_01".into(),
                    mac: MAC_A.into(),
                    address_type: "public".into(),
                    paired: false,
                    connected: false,
                },
                bluez_manager::BtDeviceWitness {
                    owner: ":1.7".into(),
                    adapter: "hci0".into(),
                    adapter_address: "00:11:22:33:44:55".into(),
                    path: "/org/bluez/hci0/dev_02_00_00_00_00_02".into(),
                    mac: MAC_B.into(),
                    address_type: "public".into(),
                    paired: false,
                    connected: false,
                },
            ],
            sampled_at: Some(at),
            ..Default::default()
        };
        snap.presented_identities = observe_bt_identities(&ctx, scope, Some(1), &snap, Some(at));
        let ticket = BtRowTicket::capture(&snap, MAC_B, at).unwrap();
        let marker = bt_identity_marker(&snap, &snap.devices[1], &ticket).unwrap();
        let pair_name = bt_labelled_name(&bt_display_name(&snap.devices[1]), marker.as_deref());
        assert_eq!(pair_name, "#2 · DualSense");

        let session = bluez_manager::BtPairSession::new(MAC_B.into(), pair_name.clone());
        let origin = BtPairOrigin::new(ticket, scope, &session)
            .with_pair_name(pair_name)
            .with_operation(42);

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            for text_scale in [1.0_f32, 1.5] {
                for viewport in [vec2(1353.0, 761.0), vec2(340.0, 260.0)] {
                    for display in [
                        BtDeviceDisplay::Requested,
                        BtDeviceDisplay::Accepted(BtRowAction::PairAndConnect),
                        BtDeviceDisplay::Accepted(BtRowAction::Connect),
                    ] {
                        let screen = Rect::from_min_size(pos2(0.0, 0.0), viewport);
                        let mut output = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                            |ui| {
                                let p = ui.painter().clone();
                                let view = bt_pair_progress_layout_for(
                                    lang, &p, screen, 1.42, text_scale, Some(&origin), &session.mac, display,
                                ).expect("progress layout must fit");
                                let g = view.geometry;
                                assert!(screen.contains_rect(g.card));
                                assert_eq!(view.body.len(), 2, "{lang:?}/{text_scale}/{display:?}");
                                assert_eq!(view.body[0].job.text, bt_pair_progress_status_for(lang, display));
                                assert_eq!(view.body[1].job.text, "#2 · DualSense");
                                assert!(
                                    !view.body[1].elided && view.body[1].size().x <= g.body.width(),
                                    "{lang:?}/{text_scale}/{viewport:?}: identity must stay unelided within body"
                                );
                                assert_eq!(view.address.job.text, MAC_B);
                                assert!(
                                    !view.address.elided
                                        && view.address.size().x <= g.address.width()
                                        && view.address.size().y <= g.address.height()
                                );
                                assert!(g.challenge.is_none() && g.field.is_none(), "no credential or input in progress modal");
                                assert!(g.buttons[1].is_none(), "single Cancel button only");
                                let cancel_rect = g.buttons[0].expect("Cancel button rect");
                                let cancel_label = view.labels[0].as_ref().expect("Cancel label galley");
                                assert_eq!(cancel_label.job.text, i18n::tr_for_language(lang, "Cancel"));
                                assert!(
                                    !cancel_label.elided
                                        && cancel_label.size().x <= cancel_rect.width()
                                        && cancel_label.size().y <= cancel_rect.height()
                                );
                                // Paint bands and verify zero overlap across body, address, and Cancel.
                                p.rect_filled(g.card, paint::radius(10.0 * 1.42), Color32::from_rgb(26, 28, 33));
                                let mut y = g.body.top();
                                let viewport_painter = p.with_clip_rect(g.body);
                                for text in &view.body {
                                    let line = Rect::from_min_size(
                                        pos2(g.body.left() + view.gap, y),
                                        vec2(g.body.width() - 2.0 * view.gap, text.size().y),
                                    );
                                    if line.intersects(g.body) {
                                        bt_pair_centered(&viewport_painter, line, text.clone(), Color32::WHITE);
                                    }
                                    y = line.bottom() + view.gap;
                                }
                                bt_pair_centered(&p, g.address, view.address.clone(), Color32::WHITE);
                                bt_pair_centered(&p, cancel_rect, cancel_label.clone(), Color32::WHITE);
                                let bands = [g.body, g.address, cancel_rect];
                                for (i, band) in bands.iter().enumerate() {
                                    assert!(band.is_positive() && g.card.contains_rect(*band));
                                    assert!(
                                        bands[i + 1..].iter().all(|other| !band.intersect(*other).is_positive()),
                                        "{lang:?}/{text_scale}/{viewport:?}: bands must not overlap"
                                    );
                                }
                            },
                        );
                        textures.finish(&mut output);
                    }
                }
            }
        }
    }

    #[test]
    fn w52_bt_pair_review_preserves_code_and_footer_at_compact_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (width, height) in [(180.0, 156.0), (320.0, 300.0), (640.0, 360.0)] {
            for s in [1.0, 1.25, 1.42, 1.5] {
                for text_scale in [1.0, 1.5] {
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let name = "Синтетическое устройство · périphérique d’essai · 虚构配对设备 ".repeat(12);
                        let note = "Сравните код · Vérifiez l’intégralité du code │ 验证完整挑战码 ".repeat(4);
                        for (entry, display_only, dock) in [
                            (false, false, None), (false, true, None), (true, false, None),
                            (true, false, Some(true)), (true, false, Some(false)),
                        ] {
                            let keyboard = dock.map(|top| if top {
                                Rect::from_min_max(screen.min, pos2(screen.right(), height * 0.45))
                            } else {
                                Rect::from_min_max(pos2(0.0, height * 0.55), screen.max)
                            });
                            let bounds = bt_pair_uncovered_review(screen, keyboard);
                            let challenge = (!entry).then_some("000042");
                            let labels = if dock.is_some() { [None, None] } else {
                                [Some("Annuler"), (!display_only).then_some("Подтвердить соединение")]
                            };
                            let view = bt_pair_review_layout(ui.painter(), bounds, s, text_scale,
                                &[("Bluetooth review", 23.0), (&name, 19.0), (&note, 17.0)],
                                "02:00:00:00:00:02", challenge, entry, labels).expect("positive review area");
                            let g = view.geometry;
                            assert!(bounds.contains_rect(g.card));
                            if let Some(keyboard) = keyboard {
                                assert!(!g.card.intersect(keyboard).is_positive());
                            }
                            assert_eq!(view.body[1].job.text, name);
                            assert_eq!(view.body[2].job.text, note);
                            assert!(view.body.iter().all(|line| !line.elided && line.size().x <= g.body.width()));
                            assert!(view.height > g.body.height());
                            assert_eq!(view.address.job.text, "02:00:00:00:00:02");
                            let full = |rect: Rect, galley: &egui::Galley| {
                                assert!(g.card.contains_rect(rect));
                                assert!(!galley.elided && galley.size().x <= rect.width()
                                    && galley.size().y <= rect.height());
                            };
                            full(g.address, &view.address);
                            if let Some((rect, code)) = g.challenge.zip(view.challenge.as_ref()) {
                                assert_eq!(code.job.text, "000042");
                                full(rect, code);
                            } else { assert!(entry); }
                            for i in 0..2 {
                                assert_eq!(g.buttons[i].is_some(), labels[i].is_some());
                                if let Some((rect, text)) = g.buttons[i].zip(view.labels[i].as_ref()) {
                                    assert_eq!(Some(text.job.text.as_str()), labels[i]);
                                    full(rect, text);
                                }
                            }
                            let bands: Vec<_> = [Some(g.body), Some(g.address), g.challenge, g.field,
                                g.buttons[0], g.buttons[1]].into_iter().flatten().collect();
                            for (i, band) in bands.iter().enumerate() {
                                assert!(band.is_positive() && g.card.contains_rect(*band));
                                assert!(bands[i + 1..].iter().all(|other| !band.intersect(*other).is_positive()));
                            }
                        }
                    });
                    textures.finish(&mut output);
                }
            }
        }
    }

    #[test]
    fn w52_bt_pair_review_fences_old_layout_input_through_the_whole_frame() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let session = bluez_manager::BtPairSession::new("02:00:00:00:00:02".into(), "fixture".into());
        let _reply = session.request(bluez_manager::BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let mut bp = BigPicture::default();
        let mut modal = BtPairModal::new(session.visible_prompt().unwrap());
        for (width, expected) in [(480.0, true), (480.0, false), (265.0, true), (265.0, false)] {
            let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 260.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
                let geometry = bt_pair_review_layout(ui.painter(), rect, 1.5, 1.5, &[("Review", 23.0)],
                    "02:00:00:00:00:02", None, false, [Some("Cancel"), Some("Pair")]).unwrap().geometry;
                assert_eq!(bt_pair_review_frame(&mut bp, &ctx, &mut modal, Some(geometry)), expected);
                modal.fresh = false;
                assert_eq!(bt_pair_review_frame(&mut bp, &ctx, &mut modal, Some(geometry)), expected);
                assert_eq!(pair_choice(expected, false, true, true), (!expected).then_some(bluez_manager::BtPairDecision::Confirm));
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w52_bt_pair_editor_back_keeps_only_the_same_pending_request() {
        use bluez_manager::{BtPairDecision, BtPairPromptKind, BtPairSession};
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let at = Instant::now();
        let mac = "02:00:00:00:00:02";
        let snap = BluetoothProbeSnapshot {
            available: true, sampled_at: Some(at),
            adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
            devices: vec![bluez_manager::BluetoothDeviceInfo { mac: mac.into(), name: "fixture".into(),
                kind: bluez_manager::BluetoothDeviceKind::Generic, paired: false, connected: false,
                rssi: None, battery_pct: None }],
            witnesses: vec![bluez_manager::BtDeviceWitness { owner: ":1.2".into(), adapter: "hci0".into(),
                adapter_address: "02:00:00:00:00:01".into(), path: "/org/bluez/hci0/dev_02_00_00_00_00_02".into(),
                mac: mac.into(), address_type: "public".into(), paired: false, connected: false }],
            ..Default::default()
        };
        let ticket = BtRowTicket::capture(&snap, mac, at).unwrap();
        let origin = ticket.id();
        let session = BtPairSession::new(mac.into(), "fixture".into());
        let mut reply = session.request(BtPairPromptKind::RequestPinCode).unwrap();
        let prompt = session.visible_prompt().unwrap();
        let id = prompt.id;
        let mut draft = session.take_entry(id).unwrap();
        draft.text = "fixture".into();
        draft.editing = true;
        assert!(session.return_entry(id, draft));
        let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        bp.settings.bt_pair_origin = Some(BtPairOrigin::new(ticket, scope, &session));
        bp.settings.bt_cache = Some((at, snap));
        bp.settings.bt_pair_session = Some(session.clone());
        bp.settings.bt_pair_modal = Some(BtPairModal::new(prompt));

        assert!(cancel_pair_back(&mut bp));
        assert_eq!(bp.focus.current, Some(Id::unique(("bt-input-edit", id))));
        assert!(session.active());
        assert_eq!(session.visible_prompt().unwrap().id, id);
        assert!(matches!(reply.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        let draft = session.take_entry(id).unwrap();
        assert!(!draft.editing);
        assert!(draft.text == "fixture");
        assert!(session.return_entry(id, draft));
        assert!(cancel_pair_back(&mut bp)); // duplicate while the parent has not rendered
        assert!(session.active());
        bp.settings.bt_pair_modal.as_mut().unwrap().review.editor_back_pending = false; // next frame
        assert!(cancel_pair_back(&mut bp));
        assert_eq!(reply.try_recv(), Ok(BtPairDecision::Reject));
        assert!(!session.active());
        assert_eq!(bp.focus.current, Some(origin));
    }

    #[test]
    fn keyboard_has_no_confirm_action_even_if_old_confirm_focus_or_input_remains() {
        use bluez_manager::BtPairDecision;
        let cancel = Id::unique("keyboard-cancel");
        let confirm = Id::unique("keyboard-confirm");
        assert_eq!(pair_focus(false, Some(confirm), cancel, None), cancel);
        assert_eq!(pair_choice(false, false, true, false), None);
        assert_eq!(pair_choice(false, true, true, false), Some(BtPairDecision::Reject));
        assert_eq!(pair_choice(true, false, true, true), None);
        assert_eq!(pair_choice(false, false, true, true), Some(BtPairDecision::Confirm));
    }

    #[test]
    fn comparison_defaults_cancel_and_back_sends_reject_to_original_row() {
        use bluez_manager::{BtPairDecision, BtPairSession};
        let (cancel, confirm) = (Id::unique("test-cancel"), Id::unique("test-confirm"));
        assert_eq!(pair_focus(true, Some(confirm), cancel, Some(confirm)), cancel);
        assert_eq!(pair_focus(false, Some(confirm), cancel, Some(confirm)), confirm);
        assert_eq!(pair_choice(true, false, true, true), None);
        assert_eq!(pair_choice(false, true, true, true), Some(BtPairDecision::Reject));
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        let at = Instant::now();
        let mac = "AA:BB:CC:DD:EE:FF";
        let snap = BluetoothProbeSnapshot {
            available: true, sampled_at: Some(at),
            adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
            devices: vec![bluez_manager::BluetoothDeviceInfo { mac: mac.into(), name: "fixture".into(),
                kind: bluez_manager::BluetoothDeviceKind::Generic, paired: false, connected: false, rssi: None, battery_pct: None }],
            witnesses: vec![bluez_manager::BtDeviceWitness { owner: ":1.2".into(), adapter: "hci0".into(),
                adapter_address: "02:00:00:00:00:02".into(), path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(),
                mac: mac.into(), address_type: "public".into(), paired: false, connected: false }],
            ..Default::default()
        };
        let ticket = BtRowTicket::capture(&snap, mac, at).unwrap();
        let session = BtPairSession::new(mac.into(), "fixture".into());
        let mut answer = session.request(bluez_manager::BtPairPromptKind::ConfirmPasskey(42)).unwrap();
        bp.settings.bt_pair_session = Some(session.clone());
        let origin = ticket.id();
        let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 2, online: true };
        bp.settings.bt_pair_origin = Some(BtPairOrigin::new(ticket, scope, &session));
        bp.settings.bt_cache = Some((at, snap));
        bp.settings.bt_pair_modal = Some(BtPairModal { fresh: false, pointer_armed: true,
            ..BtPairModal::new(session.visible_prompt().unwrap()) });
        assert!(cancel_pair_back(&mut bp));
        assert_eq!(answer.try_recv(), Ok(BtPairDecision::Reject));
        assert_eq!(session.failure(), Some(bluez_manager::BtNativeFailure::Cancelled));
        assert!(!session.active());
        assert!(session.visible_prompt().is_none());
        assert!(bp.settings.bt_pair_origin.is_some(), "paint must own the exact return park");
        assert_eq!(bp.focus.current, Some(origin));
        assert_eq!(bp.settings.rows_paused, Some(origin));
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut output=ctx.run_ui(egui::RawInput {focused:true,..Default::default()},|ui| {
            bp.focus.begin(ui,None,false);
            assert!(restore_closed_bt_pair(&mut bp,&ctx,&session,scope,true,at));
            bp.settings.cancel_bt_pair();
        });
        textures.finish(&mut output);
        assert!(bp.settings.bt_pair_modal.is_none());
        assert!(bp.settings.bt_pair_origin.is_none());
    }

    #[test]
    fn w52_pair_close_waits_for_same_device_after_the_receipt_retires_the_list() {
        use bluez_manager::{BtDeviceWitness, BtPairSession};
        let at = Instant::now();
        let old = BtRowTicket {
            observed_at: at,
            target: BtDeviceWitness {
                owner: ":1.42".into(),
                adapter: "hci0".into(),
                adapter_address: "02:00:00:00:00:01".into(),
                path: "/org/bluez/hci0/dev_02_00_00_00_00_02".into(),
                mac: "02:00:00:00:00:02".into(),
                address_type: "public".into(),
                paired: false,
                connected: false,
            },
            controller: None,
            mode: BtRowAction::PairAndConnect,
        };
        let mut next = old.clone();
        next.observed_at += Duration::from_millis(1);
        next.target.paired = true;
        next.mode = BtRowAction::for_device(true, false);
        assert_ne!(old.id(), next.id());

        for case in ["same", "gone", "duplicate", "replaced", "controller", "stale", "other_scope", "moved",
            "retired_before_close", "retired_after_parking", "explicit_back", "explicit_back_retired"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(BLUETOOTH, 0.0);
            let scope = RadioSettingsVisit { page_epoch: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
                owner: Some(7), login_epoch: 2, online: true };
            let session = BtPairSession::new(old.target.mac.clone(), "fixture".into());
            bp.settings.bt_pair_origin = Some(BtPairOrigin::new(old.clone(), scope, &session));
            if case == "retired_before_close" {
                session.retire_target();
            } else if !matches!(case,"retired_after_parking" | "explicit_back" | "explicit_back_retired") {
                session.cancel(); // Worker failure before a prompt was ever drawn.
            }
            let return_from = if case == "moved" { Id::unique("another-bluetooth-row") } else { old.id() };
            restore_modal_origin(&mut bp, return_from);
            if matches!(case,"explicit_back" | "explicit_back_retired") {
                bp.settings.bt_pair_session = Some(session.clone());
                assert!(cancel_pair_back(&mut bp), "explicit B edge belongs to current pairing");
                assert!(!session.active());
                assert!(bp.settings.bt_pair_origin.is_some(), "ROOT paint still owns the exact park");
                assert_eq!(bp.focus.current, Some(old.id()), "missing cache must not lose the original before paint");
                assert!(cancel_pair_back(&mut bp), "repeated B before paint cannot pop parent");
            }

            let mut close_frame = None;
            let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                close_frame = Some(ctx.cumulative_frame_nr());
                assert_eq!(restore_closed_bt_pair(&mut bp, &ctx, &session, scope, false, at),
                    case != "moved");
                if matches!(case,"explicit_back" | "explicit_back_retired") { bp.settings.cancel_bt_pair(); }
            });
            textures.finish(&mut output);
            let publication_key = Id::unique(("bp-bt-presented-root", scope.viewport));
            let publication = ctx.data(|d| d.get_temp::<BtPublication>(publication_key));
            if case == "moved" {
                assert_eq!(bp.focus.current, Some(return_from));
                assert!(publication.is_none(), "user movement must not park an old ticket");
                continue;
            }
            assert_eq!(bp.focus.current, Some(bt_forget_refresh_origin()));
            let publication = publication.expect("pair close parks only the original row");
            assert_eq!(Some(publication.frame), close_frame);
            assert_eq!(publication.visit.scope, scope);
            assert!(publication.visit.rows.is_empty());
            if case == "retired_before_close" {
                assert!(publication.parked.is_none(), "a retired request must not park focus");
            } else {
                assert!(
                    matches!(
                        publication.parked.as_ref(),
                        Some(BtParkedFocus::Pair(BtPresentedRow::Device(ticket), parked_session))
                            if ticket == &old && std::sync::Arc::ptr_eq(parked_session, &session)
                    ),
                    "{case}: parked focus must retain the original row and request"
                );
            }
            let mut waiting = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                publish_bluetooth_rows(&mut bp, &ctx, BtPresentedVisit { scope, rows: vec![] }, true);
            });
            textures.finish(&mut waiting);
            if matches!(case,"retired_after_parking" | "explicit_back_retired") {
                session.retire_target();
            }

            let mut other = next.clone();
            other.target.mac = "02:00:00:00:00:03".into();
            other.target.path = "/org/bluez/hci0/dev_02_00_00_00_00_03".into();
            let mut visit = BtPresentedVisit { scope, rows: vec![BtPresentedRow::Device(other)] };
            let mut candidate = next.clone();
            match case {
                "replaced" => candidate.target.owner = ":1.43".into(),
                "controller" => candidate.controller = Some((9, "hci0".into())),
                "stale" => candidate.observed_at = at,
                "other_scope" => visit.scope.login_epoch += 1,
                _ => {}
            }
            if case != "gone" {
                visit.rows.push(BtPresentedRow::Device(candidate));
            }
            if case == "duplicate" {
                visit.rows.push(BtPresentedRow::Device(next.clone()));
            }
            let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                publish_bluetooth_rows(&mut bp, &ctx, visit.clone(), false);
            });
            textures.finish(&mut output);
            let expected = if matches!(case,"same" | "explicit_back") { next.id() } else { bt_forget_refresh_origin() };
            assert_eq!(bp.focus.current, Some(expected), "{case}");
            assert!(!bp.focus.controller_press_on(next.id()), "{case}");
        }
    }

    #[test]
    fn row_labels_are_nonempty_and_distinct() {
        let (left, right) = display_color_labels(DISPLAY_COLOR_DISCLOSURE, "action").unwrap();
        assert!(!left.trim().is_empty()); assert_eq!(right, "action");
        assert_ne!(bluetooth_refresh_label(), bluetooth_status_label());
    }
}

#[cfg(test)]
mod uiw06_system_controls {
    use super::*;

    #[test]
    fn system_language_clock_zone_and_device_order_survives_gap_layout() {
        let mut rows = steam_system_controls(SteamClockPreference { zone: 4, ..SteamClockPreference::default() }, true, None, update_channels::UpdateRows::default());
        assert!(matches!(&rows[0], Row::Choice { key, step, .. } if key == "gen-lang" && step.menu.is_some()));
        let pos = |key: &str| rows.iter().position(|r| match r {
            Row::Choice { key: k, .. } | Row::Toggle { key: k, .. } => k == key, _ => false,
        }).unwrap();
        assert_eq!(pos("sys-clock-24h") + 1, pos("sys-launcher-clock-zone"));
        let len = rows.len();
        insert_gap2_clock(&mut rows, 4);
        assert_eq!(rows.len(), len);
        assert!(!rows.iter().any(|r| matches!(r, Row::Button {key, ..} if key == "sys-clock-sync-check")));
    }

    #[test]
    fn w53_ingame_system_timezone_row_is_not_dead_session_state() {
        let info = |label: &str| Row::Info { label: label.into(), value: String::new() };
        for zone in [0, 2, 4] {
            let pref = SteamClockPreference { zone, ..SteamClockPreference::default() };
            let mut rows = vec![info("language"), Row::SystemGroupHeading { group: SystemGroup::Updates },
                info("update"), Row::SystemGroupHeading { group: SystemGroup::Device }, info("device")];
            let slot = gap2_system_clock_slot(&rows);
            insert_gap2_clock_row(&mut rows, || steam_launcher_only_timezone_row(pref));
            assert!(matches!(rows[slot], Row::SystemGroupHeading { group: SystemGroup::Clock }));
            let Row::Info { label, value } = &rows[slot + 1] else { panic!("expected readonly launcher information") };
            assert_eq!(label, t!("Launcher clock time zone"));
            assert_eq!(value, &format!("{} · {}", i18n::tr(GAP2_CLOCK_ZONES[zone].0), t!("Available in the launcher")));
            assert!(matches!(rows[slot + 2], Row::SystemGroupHeading { group: SystemGroup::Device }));
            assert!(!rows.iter().any(|row| matches!(row, Row::Choice { key, .. } if key == "sys-launcher-clock-zone")));
            let len = rows.len();
            insert_gap2_clock_row(&mut rows, || panic!("must not duplicate readonly timezone"));
            assert_eq!(rows.len(), len);

            let mut launcher = steam_system_controls(pref, true, None, update_channels::UpdateRows::default());
            let len = launcher.len();
            insert_gap2_clock_row(&mut launcher, || panic!("must preserve the real launcher choice"));
            assert_eq!(launcher.len(), len);
            assert!(launcher.iter().any(|row| matches!(row, Row::Choice { key, step, .. }
                if key == "sys-launcher-clock-zone" && step.menu.as_ref().is_some_and(|menu| menu.selected == Some(zone)))));
        }
    }

    #[test]
    fn launcher_clock_preference_roundtrip_and_invalid_values() {
        let pref = SteamClockPreference { version: 1, use_24h: false, zone: 4 };
        assert_eq!(decode_steam_clock(&serde_json::to_string(&pref).unwrap()), Some(pref));
        for raw in [
            r#"{"version":2,"use_24h":true,"zone":0}"#,
            r#"{"version":1,"use_24h":true,"zone":6}"#,
            r#"{"version":1,"zone":0}"#,
            r#"{"version":1,"use_24h":false,"zone":0,"unknown":true}"#,
        ] { assert_eq!(decode_steam_clock(raw), None); }
        assert_eq!(gap2_clock_at(4, 16 * 3600).as_deref(), Some("00:00"));
    }

    #[test]
    fn w53_m35g_clock_unknown_is_not_runtime_fallback_or_known_readonly() {
        use std::io::ErrorKind;
        for lang in [i18n::Lang::SimplifiedChinese,i18n::Lang::English] {
            crate::builtin::with_language(lang,|| {
                let initial=SteamClockPreference::default();
                let beijing=SteamClockPreference { zone:4, ..initial };
                let singapore=SteamClockPreference { use_24h:false,zone:5,..initial };
                let rows=|state| steam_system_controls_readback(state,None,update_channels::UpdateRows::default());
                let assert_unknown=|state:SteamClockReadback| {
                    assert!(!state.known && !state.writable);
                    assert!(!state.can_edit(initial) && !state.can_edit(beijing));
                    let mut projected=rows(state);
                    for name in [t!("24-hour clock"),t!("Launcher clock time zone")] {
                        assert!(projected.iter().any(|row| matches!(row,Row::Info{label,value}
                            if label==name && value.starts_with(t!("Unknown")) && value.contains(steam_clock_unknown_note()))));
                    }
                    assert!(!projected.iter().any(|row| match row {
                        Row::Toggle{key,..}|Row::Choice{key,..}=>matches!(key.as_str(),"sys-clock-24h"|"sys-launcher-clock-zone"),
                        _=>false,
                    }));
                    let len=projected.len();
                    insert_gap2_clock_row(&mut projected,||panic!("unknown row must not gain an action"));
                    assert_eq!(projected.len(),len);
                    assert!(matches!(steam_launcher_timezone_readback(state),Row::Info{value,..}
                        if value.starts_with(t!("Unknown")) && !value.contains(i18n::tr(GAP2_CLOCK_ZONES[0].0))));
                };
                let mut state=SteamClockReadback::default();
                assert_eq!(state.preference,initial);
                assert_unknown(state); // unavailable config path, not a verified first run
                for read in [Ok("broken json".to_owned()),Err(ErrorKind::PermissionDenied.into()),
                    Err(ErrorKind::InvalidData.into())] {
                    let observed=decode_steam_clock_readback(read);
                    assert!(observed.is_err());
                    state.refresh(observed.ok().map(|pref|(pref,true)));
                    assert_eq!(state.preference,initial);
                    assert_unknown(state);
                }

                // A genuine missing file has the established first-run
                // default, unlike missing path information or read errors.
                let missing=decode_steam_clock_readback(Err(ErrorKind::NotFound.into())).unwrap();
                assert_eq!(missing,initial);
                state.refresh(Some((missing,true)));
                assert!(state.can_edit(initial));
                let known=rows(state);
                assert!(known.iter().any(|row|matches!(row,Row::Toggle{key,on:true,enabled:true,..}
                    if key=="sys-clock-24h")));
                assert!(known.iter().any(|row|matches!(row,Row::Choice{key,step,..}
                    if key=="sys-launcher-clock-zone" && step.menu.as_ref().is_some_and(|m|m.selected==Some(0)))));

                // Confirmed but read-only Beijing exposes the real value, with
                // the original disabled toggle and no zone picker.
                state.refresh(Some((beijing,false)));
                assert!(!state.can_edit(beijing));
                let readonly=rows(state);
                assert!(readonly.iter().any(|row|matches!(row,Row::Toggle{key,on:true,enabled:false,..}
                    if key=="sys-clock-24h")));
                assert!(readonly.iter().any(|row|matches!(row,Row::Info{label,value}
                    if label==t!("Launcher clock time zone") && value.contains(i18n::tr(GAP2_CLOCK_ZONES[4].0))
                        && value.contains(steam_clock_note(false)))));
                assert!(!readonly.iter().any(|row|matches!(row,Row::Choice{key,..} if key=="sys-launcher-clock-zone")));
                assert!(matches!(steam_launcher_timezone_readback(state),Row::Info{value,..}
                    if value.contains(i18n::tr(GAP2_CLOCK_ZONES[4].0))));

                // Loss of readback retires old input but leaves the runtime
                // clock's last fallback intact. A repaired 12h+Singapore
                // readback is a distinct choice (same UTC offset as Beijing).
                state.refresh(None);
                assert_eq!(state.preference,beijing);
                assert_unknown(state);
                let repaired=decode_steam_clock_readback(Ok(serde_json::to_string(&singapore).unwrap())).unwrap();
                state.refresh(Some((repaired,true)));
                assert!(state.can_edit(singapore));
                assert!(!state.can_edit(beijing) && !state.can_edit(initial));
                let repaired_rows=rows(state);
                assert!(repaired_rows.iter().any(|row|matches!(row,Row::Toggle{key,on:false,enabled:true,..}
                    if key=="sys-clock-24h")));
                assert!(repaired_rows.iter().any(|row|matches!(row,Row::Choice{key,value,step,..}
                    if key=="sys-launcher-clock-zone" && value==i18n::tr(GAP2_CLOCK_ZONES[5].0)
                        && step.menu.as_ref().is_some_and(|m|m.selected==Some(5)))));
                assert!(matches!(steam_launcher_timezone_readback(state),Row::Info{value,..}
                    if value.contains(i18n::tr(GAP2_CLOCK_ZONES[5].0))));
                assert_eq!(gap2_clock_at(4,0),gap2_clock_at(5,0));
            });
        }
    }

    #[test]
    fn w53_m35p_clock_visit_refreshes_both_rows_and_retires_old_select() {
        use crate::bigpicture::{Press, focus::Dir};
        use std::cell::Cell;
        for (before, after) in [(i18n::Lang::English, i18n::Lang::SimplifiedChinese),
            (i18n::Lang::SimplifiedChinese, i18n::Lang::English)] {
            for (width, scale, pct) in [(900.0, 1.0, 100_u8), (490.0, 1.5, 150)] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("launcher_clock.json");
                let beijing = SteamClockPreference { version: 1, use_24h: true, zone: 4 };
                let singapore = SteamClockPreference { use_24h: false, zone: 5, ..beijing };
                assert!(save_steam_clock_at(&path, SteamClockPreference::default(), beijing));
                let ctx = egui::Context::default();
                ::ui::install_fonts(&ctx);
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 720.0));
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.open_settings_at(SYSTEM, 0.0);
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                let owner = Id::unique(("bp-set-row", SYSTEM, "sys-launcher-clock-zone"));
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids = vec![owner];
                let mut cache = SteamClockCache::default();
                let reads = Cell::new(0);
                let time = Instant::now();
                let mut drive = |bp: &mut BigPicture, lang, system: bool, open: bool,
                    press: Option<Press>| {
                    bp.settings.section = if system { SYSTEM } else { AUDIO };
                    let mut shown = None;
                    let mut picked = None;
                    let mut pressed: Vec<_> = press.map(|p| (p, false)).into_iter().collect();
                    let raw = egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
                    let mut out = ctx.run_ui(raw, |ui| crate::builtin::with_language(lang, || {
                        if !system { return; } // A rail visit to another section does not project System.
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                        let input = capture_settings_dropdown(bp, &ctx, &mut pressed, true, true);
                        let mut read = || {
                            reads.set(reads.get() + 1);
                            Some((load_steam_clock(&path).ok()?, steam_clock_storage_writable(&path)))
                        };
                        let receipt = cache.sample(steam_clock_settings_access(bp, &ctx), time, &mut read);
                        // A second projection in the same pass must not sample again.
                        let _ = cache.sample(steam_clock_settings_access(bp, &ctx), time, &mut read);
                        let rows = steam_system_controls_readback(receipt, None, update_channels::UpdateRows::default());
                        let hours = rows.iter().find_map(|r| match r {
                            Row::Toggle { key, on, enabled: true, .. } if key == "sys-clock-24h" => Some(*on),
                            _ => None,
                        });
                        for row in rows {
                            if let Row::Choice { key, label, value, step, .. } = row
                                && key == "sys-launcher-clock-zone" {
                                shown = Some((hours, value.clone(), step.menu.as_ref().and_then(|m| m.selected)));
                                route_listed_setting_row(bp, &ctx, owner, &label, &value, true, open, step);
                            }
                        }
                        if let Some((section, row, choice)) = bp.settings.listed_dropdown.draw(ui, screen, scale, &input, None) {
                            restore_listed_choice(bp, section, row);
                            picked = choice.map(|(step, i)| (i, step.menu.unwrap().entries[i].0.clone()));
                        }
                    }));
                    textures.finish(&mut out);
                    (shown, picked)
                };
                let expected = |p: SteamClockPreference, lang| crate::builtin::with_language(lang, ||
                    Some((Some(p.use_24h), i18n::tr(GAP2_CLOCK_ZONES[p.zone].0).to_owned(), Some(p.zone))));
                assert_eq!(drive(&mut bp, before, true, true, None).0, expected(beijing, before));
                assert!(bp.settings.listed_dropdown.is_open());
                // An intervening redraw is not a new visit and has no persistence side effect.
                assert_eq!(drive(&mut bp, before, true, false, None).0, expected(beijing, before));
                assert!(bp.settings.listed_dropdown.focus.current.is_some(), "the retiring picker had a live focus");
                assert_eq!(reads.get(), 1);
                drive(&mut bp, before, false, false, None);
                assert!(save_steam_clock_at(&path, beijing, singapore));
                let changed = drive(&mut bp, after, true, false, Some(Press::A));
                assert_eq!(changed, (expected(singapore, after), None));
                assert_eq!(reads.get(), 2);
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.settings.last_focus, Some(owner));
                assert!(!save_steam_clock_at(&path, beijing, beijing));
                assert_eq!(load_steam_clock(&path).unwrap(), singapore);
                drive(&mut bp, after, true, true, None);
                drive(&mut bp, after, true, false, None);
                // Navigate the live picker, whose option IDs belong to this opening.
                assert!(drive(&mut bp, after, true, false, Some(Press::Move(Dir::Up))).1.is_none());
                assert!(drive(&mut bp, after, true, false, Some(Press::B)).1.is_none());
                assert_eq!(bp.settings.last_focus, Some(owner));
                assert!(!bp.settings.listed_dropdown.is_open());
                drive(&mut bp, after, true, true, None);
                drive(&mut bp, after, true, false, None);
                assert_eq!(load_steam_clock(&path).unwrap(), singapore, "Back made no change");
                // A fresh Select must follow navigation as a distinct input, not a fabricated ID.
                assert!(drive(&mut bp, after, true, false, Some(Press::Move(Dir::Up))).1.is_none());
                let (index, key) = drive(&mut bp, after, true, false, Some(Press::A)).1
                    .expect("fresh native Select after moving from Singapore to Beijing");
                assert_eq!((index, key.as_str()), (4, "4"));
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.settings.last_focus, Some(owner));
                assert_eq!(reads.get(), 2);
                // Only an actual native Select reaches the synthetic file's production CAS.
                let zone = ChoiceChange::Pick(index).index(GAP2_CLOCK_ZONES.len(), singapore.zone);
                let picked = SteamClockPreference { zone, ..singapore };
                assert!(save_steam_clock_at(&path, singapore, picked));
                assert_eq!(load_steam_clock(&path).unwrap(), SteamClockPreference { zone: 4, ..singapore });
            }
        }
    }

    #[test]
    fn w53_m35p_clock_visit_preserves_readonly_unknown_and_throttled_recovery() {
        let mut cache = SteamClockCache::default();
        let pref = SteamClockPreference { version: 1, use_24h: false, zone: 5 };
        let now = Instant::now();
        let later = now + Duration::from_secs(2);
        let ro = cache.sample(ClockAccess::Enter, now, || Some((pref, false)));
        assert!(ro.known && !ro.writable && !ro.can_edit(pref));
        assert_eq!(cache.sample(ClockAccess::Paint, now, || panic!("too early")), ro);
        let unknown = cache.sample(ClockAccess::Enter, now, || None);
        assert!(!unknown.known && !unknown.writable && !unknown.can_edit(pref));
        assert_eq!(unknown.preference, pref, "keep only the runtime fallback");
        assert_eq!(cache.sample(ClockAccess::Cached, later, || panic!("header does not retry")), unknown);
        let recovered = cache.sample(ClockAccess::Paint, later, || Some((pref, true)));
        assert!(recovered.can_edit(pref));
        assert_eq!(cache.sample(ClockAccess::Paint, later + Duration::from_secs(10),
            || panic!("known/writable does not poll")), recovered);
        assert_eq!(cache.sample(ClockAccess::Enter, later, || Some((pref, true))), recovered);
    }

    #[test]
    fn launcher_clock_persistence_readback_and_invalid_file_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher_clock.json");
        let previous = SteamClockPreference::default();
        let next = SteamClockPreference { use_24h: false, zone: 4, ..previous };
        assert_eq!(load_steam_clock(&path).unwrap(), previous);
        assert!(save_steam_clock_at(&path, previous, next));
        assert_eq!(load_steam_clock(&path).unwrap(), next);
        assert!(!save_steam_clock_at(&path, previous, previous));
        assert_eq!(load_steam_clock(&path).unwrap(), next);
        assert!(save_steam_clock_at(&path, next, previous));
        assert_eq!(load_steam_clock(&path).unwrap(), previous);
        let original_permissions = std::fs::metadata(&path).unwrap().permissions();
        let mut read_only = original_permissions.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&path, read_only).unwrap();
        assert_eq!(load_steam_clock(&path).unwrap(), previous);
        assert!(!save_steam_clock_at(&path, previous, next));
        std::fs::set_permissions(&path, original_permissions).unwrap();
        assert_eq!(load_steam_clock(&path).unwrap(), previous);
        std::fs::write(&path, b"invalid").unwrap();
        assert!(!save_steam_clock_at(&path, previous, next));
        assert_eq!(std::fs::read(&path).unwrap(), b"invalid");
    }

    #[test]
    fn m29yg_clock_zone_readonly_hides_action_migrates_focus_and_recovers_on_readback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher_clock.json");
        let mid = SteamClockPreference { version: 1, use_24h: true, zone: 2 };
        let other = SteamClockPreference { zone: 3, ..mid };
        assert!(save_steam_clock_at(&path, SteamClockPreference::default(), mid));
        let saved_bytes = std::fs::read(&path).unwrap();

        let original_permissions = std::fs::metadata(&path).unwrap().permissions();
        let mut read_only = original_permissions.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&path, read_only).unwrap();
        assert!(!steam_clock_storage_writable(&path));
        assert_eq!(load_steam_clock(&path).unwrap(), mid);
        assert!(!save_steam_clock_at(&path, mid, other));
        assert_eq!(std::fs::read(&path).unwrap(), saved_bytes, "readonly preference must perform zero writes");

        let mut readonly_rows = steam_system_controls(mid, false, None, update_channels::UpdateRows::default());
        assert!(readonly_rows.iter().any(|r| matches!(r, Row::Toggle { key, enabled: false, .. } if key == "sys-clock-24h")));
        assert!(!readonly_rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "sys-launcher-clock-zone")));
        let zone_label = i18n::tr(GAP2_CLOCK_ZONES[mid.zone].0);
        let note = steam_clock_note(false);
        assert!(readonly_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label == t!("Launcher clock time zone") && value.contains(zone_label) && value.contains(note))));
        let readonly_len = readonly_rows.len();
        insert_gap2_clock(&mut readonly_rows, mid.zone);
        assert_eq!(readonly_rows.len(), readonly_len, "gap2 insert must not re-add interactive zone over read-only row");

        // When the focused zone row retires to read-only, vertical navigation migrates to its neighbor.
        let [clock_id, zone_id, next_id] = ["sys-clock-24h", "sys-launcher-clock-zone", "sys-client-update-channel"].map(Id::new);
        assert_eq!(system_vertical_row(&[clock_id, next_id], zone_id, Dir::Down, Some(1)), Some(next_id));
        assert_eq!(system_vertical_row(&[clock_id, next_id], zone_id, Dir::Up, Some(1)), Some(next_id));

        // Restoring writability and reading back restores the interactive choice row.
        std::fs::set_permissions(&path, original_permissions).unwrap();
        assert!(steam_clock_storage_writable(&path));
        let recovered = load_steam_clock(&path).unwrap();
        assert_eq!(recovered, mid);
        let writable_rows = steam_system_controls(recovered, true, None, update_channels::UpdateRows::default());
        assert!(writable_rows.iter().any(|r| matches!(r, Row::Choice { key, value, at_start: false, at_end: false, step, .. }
            if key == "sys-launcher-clock-zone" && value == zone_label && step.menu.is_some())));
    }

    #[test]
    fn w13_settings_uses_each_signed_update_channel_once_before_clock() {
        // Retain the established test selector; the official OS/Steam channels
        // precede the clock, while the independent Aurora channel follows it.
        // Real row projection, synthetic unavailable providers; no refresh or
        // settings read. Stable keys survive the official group separation.
        let rows = steam_system_controls(SteamClockPreference::default(), false, None, update_channels::unavailable_fixture_rows());
        let groups = rows.iter().filter_map(|row| match row {
            Row::SystemGroupHeading { group } => Some(*group), _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(groups, [SystemGroup::Updates, SystemGroup::BetaParticipation,
            SystemGroup::Clock, SystemGroup::Maintenance, SystemGroup::Device]);
        let position = |wanted: &str| {
            let hits = rows.iter().enumerate().filter_map(|(index, row)| match row {
                Row::Choice { key, .. } | Row::Toggle { key, .. } | Row::Button { key, .. }
                    if key == wanted => Some(index), _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(hits.len(), 1, "{wanted}");
            hits[0]
        };
        let heading = |wanted| rows.iter().position(|r|
            matches!(r, Row::SystemGroupHeading {group} if *group == wanted)).unwrap();
        let language = position("gen-lang");
        let os = position("sys-os-update-channel");
        let steam = position("sys-steam-update-channel");
        let clock = position("sys-clock-24h");
        assert!(!rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "sys-launcher-clock-zone")));
        let zone = rows.iter().position(|r| matches!(r, Row::Info { label, value }
            if label == t!("Launcher clock time zone") && value.contains(steam_clock_note(false)))).unwrap();
        let client = position("sys-client-update-channel");
        assert_eq!(language, 0);
        assert!(language < heading(SystemGroup::Updates));
        assert!(heading(SystemGroup::BetaParticipation) < os && os < steam && steam < heading(SystemGroup::Clock));
        assert_eq!(clock + 1, zone);
        assert!(zone < heading(SystemGroup::Maintenance) && heading(SystemGroup::Maintenance) < client);
        let primary = position("sys-os-update-read-retry");
        assert_eq!(primary, heading(SystemGroup::Updates) + 1);
        assert!(primary < heading(SystemGroup::BetaParticipation));
        assert!(matches!(&rows[primary], Row::Button { label, .. } if label == t!("Check for updates")));
        assert!(client < position("sys-client-update-read-retry"));
        assert!(client < heading(SystemGroup::Device));
        assert!(matches!(&rows[steam], Row::Choice {step, value, note, at_start:true, at_end:true, ..}
            if step.menu.is_none() && value == t!("Unknown") && !note.is_empty()));
        assert!(matches!(&rows[os], Row::Choice {step, ..} if step.menu.is_none()));
        assert!(matches!(&rows[client], Row::Choice {step, ..} if step.menu.is_none()));
    }

    #[test]
    fn m28e_system_installed_build_reuses_the_device_version_detail() {
        let mut hw = HardwareProbeSnapshot::default();
        hw.system.read_os_release_identity("NAME=Armada\nVERSION_ID=44\n");
        let mut complete = HardwareProbeSnapshot { wake: 7, ..Default::default() };
        complete.system.read_os_release_identity("PRETTY_NAME=\"Armada 44 LTS\"\nVERSION_ID=44\n");
        let fresh = complete.system_snapshot_at(7);
        let stale = complete.system_snapshot_at(8);
        for (installed, hw, expected, separate) in [
            (Some("44 · 20261211.61f7c3c"), Some(&hw), Some("Armada 44 · 20261211.61f7c3c"), None),
            (Some("45 · other"), Some(&hw), Some("Armada 44"), Some("45 · other")),
            (Some("44 · 20261211.61f7c3c"), None, Some("44 · 20261211.61f7c3c"), None),
            (None, Some(&hw), Some("Armada 44"), None),
            (None, None, Some(t!("Unknown")), None),
            (Some("44"), fresh, Some("Armada 44 LTS"), Some("44")),
            (Some("45"), fresh, Some("Armada 44 LTS"), Some("45")),
            (Some("44 · 20261211.61f7c3c"), fresh, Some("Armada 44 LTS"), Some("44 · 20261211.61f7c3c")),
            (None, fresh, Some("Armada 44 LTS"), None),
            (Some("45"), stale, Some("45"), None),
            (None, stale, Some(t!("Unknown")), None),
        ] {
            let mut updates = update_channels::unavailable_fixture_rows();
            updates.installed_os_version = installed.map(str::to_owned);
            let rows = steam_system_controls(SteamClockPreference::default(), false, hw, updates);
            let start = rows.iter().position(|row| matches!(row,
                Row::SystemGroupHeading { group: SystemGroup::Updates })).unwrap();
            let beta = rows.iter().position(|row| matches!(row,
                Row::SystemGroupHeading { group: SystemGroup::BetaParticipation })).unwrap();
            let device = rows.iter().position(|row| matches!(row,
                Row::SystemGroupHeading { group: SystemGroup::Device })).unwrap();
            assert_eq!(beta - start, 3, "only the update control and its status precede beta");
            let versions = rows.iter().enumerate().filter_map(|(index, row)| match row {
                Row::Info { label, value } if label == t!("OS Version") => Some((index, value.as_str())),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(versions.len(), expected.is_some() as usize);
            if let Some(expected) = expected {
                assert!(versions[0].0 > device);
                assert_eq!(versions[0].1, expected);
            }
            let boot_label = steam_system_booted_version_label(i18n::language());
            let boot_rows = rows.iter().enumerate().filter_map(|(index, row)| match row {
                Row::Info { label, value } if label == boot_label => Some((index, value.as_str())),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(boot_rows.len(), separate.is_some() as usize);
            if let Some(separate) = separate {
                assert_eq!(boot_rows[0], (versions[0].0 + 1, separate));
            }
        }
    }

    #[test]
    fn w50_system_group_headers_keep_language_and_scale_independent_identity() {
        let groups = [SystemGroup::Updates, SystemGroup::ClientPackage, SystemGroup::BetaParticipation,
            SystemGroup::Clock, SystemGroup::Maintenance, SystemGroup::Device];
        let keys = ["Updates", "Client update package", "Beta Participation",
            "System Settings", "Aurora maintenance", "Device and build information"];
        let chinese = ["更新", "客户端更新包", "参与测试", "系统设置", "Aurora 维护", "设备与构建信息"];
        for lang in i18n::Lang::ALL {
            let labels = groups.map(|group| group.title_for(lang));
            assert!(labels.iter().all(|label| !label.trim().is_empty()));
            assert_eq!(labels.iter().collect::<std::collections::BTreeSet<_>>().len(), groups.len());
            assert_eq!(labels,keys.map(|key|i18n::tr_for_language(lang,key)));
            if lang == i18n::Lang::SimplifiedChinese { assert_eq!(labels,chinese); }
            if lang != i18n::Lang::English {
                assert!(labels.iter().zip(keys).all(|(label,key)|*label!=key));
            }
            for scale in [1.0_f32, 1.25, 1.5] {
                for width in [340.0_f32, 1000.0] {
                    let mut y = 0.0;
                    for group in groups {
                        assert!(!group.title_for(lang).is_empty());
                        let r = steam_system_group_rect(egui::pos2(0.0,y), width, scale);
                        assert!((r.width()-width).abs() < 0.01);
                        assert!((r.height()-36.0*scale).abs() < 0.01);
                        assert!(r.top() > y && r.bottom() > r.top());
                        y = r.bottom();
                    }
                }
            }
        }
    }

    #[test]
    fn local_or_zoned_clock_preserves_midnight_noon_and_invalid_readback() {
        assert_eq!(steam_clock_text("00:07", false), Some(format!("12:07 {}", t!("AM"))));
        assert_eq!(steam_clock_text("12:00", false), Some(format!("12:00 {}", t!("PM"))));
        assert_eq!(steam_clock_text("23:59", true).as_deref(), Some("23:59"));
        assert!(steam_clock_text("--:--", false).is_none());
        assert!(steam_clock_text("24:00", false).is_none());
        assert!(steam_clock_text("24:00", true).is_none());
    }

    #[test]
    fn w53_m28y_follow_system_formats_one_current_projection_across_wake() {
        let mut pref = SteamClockPreference { use_24h: false, ..SteamClockPreference::default() };
        let project = |pref, system_hm: &str| {
            steam_launcher_clock_text(pref, system_hm, || panic!("follow system must not take another reading"))
                .unwrap_or_else(|| system_hm.to_owned())
        };

        // These are successive frames from the real SystemStatus contract:
        // old confirmed time, no valid post-wake sample, then fresh midnight.
        assert_eq!(project(pref, "23:59"), format!("11:59 {}", t!("PM")));
        assert_eq!(project(pref, "--:--"), "--:--");
        assert_eq!(project(pref, "00:00"), format!("12:00 {}", t!("AM")));
        assert_eq!(project(pref, "12:00"), format!("12:00 {}", t!("PM")));

        pref.use_24h = true;
        assert_eq!(project(pref, "--:--"), "--:--");
        assert_eq!(project(pref, "00:00"), "00:00");
        assert_eq!(project(pref, "12:00"), "12:00");

        // An explicitly selected launcher zone still derives from UTC
        // and remains independent of the host-local status sample.
        pref.zone = 4;
        assert_eq!(steam_launcher_clock_text(pref, "--:--", || Some(16 * 3600)).as_deref(), Some("00:00"));
        assert!(steam_launcher_clock_text(pref, "23:59", || None).is_none());
    }

    #[test]
    fn audio_master_has_no_action_without_attested_volume_capability() {
        let mut bp = BigPicture::default();
        let mut output = SettingsAudioNode {
            target: SettingsAudioTarget {
                server: audio_mixer::SettingsAudioServer { cookie: 1, socket_device: 2, socket_inode: 3 },
                kind: SettingsAudioKind::Output, index: 10, serial: 7, name: "synthetic-output".into(),
            },
            label: "Synthetic output".into(), volume: Some(45), mute: Some(false), is_default: true,
            active_profile: None, profiles: Vec::new(),
        };
        let available = |bp: &BigPicture, node: Option<&SettingsAudioNode>| settings_master_volume_available(
            bp.sys_status.can_set_volume, bp.sys_status.volume_percent, node,
        );
        bp.sys_status.can_set_volume = true;
        bp.sys_status.volume_percent = None;
        assert!(!available(&bp, Some(&output)));
        bp.sys_status.volume_percent = Some(45);
        bp.sys_status.can_set_volume = false;
        assert!(!available(&bp, Some(&output)));
        bp.sys_status.can_set_volume = true;
        assert!(available(&bp, Some(&output)));
        assert!(!available(&bp, None));
        output.is_default = false;
        assert!(!available(&bp, Some(&output)));
        output.is_default = true;
        output.target.serial = 0;
        assert!(!available(&bp, Some(&output)));
        output.target.serial = 7;
        output.mute = None;
        assert!(!available(&bp, Some(&output)));
    }
}

#[test]
fn w09_a1_bluetooth_profile_does_not_choose_first_when_unknown_or_ambiguous() {
    assert_eq!(unique_bt_active_profile(&["a2dp", "hfp"], "hfp", |s| *s), Some(1));
    assert_eq!(unique_bt_active_profile(&["a2dp", "hfp"], "off", |s| *s), None);
    assert_eq!(unique_bt_active_profile(&["a2dp", "a2dp"], "a2dp", |s| *s), None);
    assert_eq!(unique_bt_active_profile::<&str>(&[], "a2dp", |s| *s), None);
}

#[cfg(test)]
#[test]
fn m29i_system_diagnostic_rows_expose_touchscreen_and_display_ppi_provenance() {
    use super::super::system::{
        CurrentOutputDensityReadback as Density, OutputDensityUnavailableReason as DensityReason,
        OutputRotation, TouchscreenAbsentSource as Absent, TouchscreenReadback as Touch,
        TouchscreenSource as Source, TouchscreenUnavailableReason as TouchReason,
        VerifiedOutputDensity, VerifiedOutputIdentity,
    };

    let all_touch = [
        Touch::Pending,
        Touch::Detected(Source::SysfsInput),
        Touch::Detected(Source::RuntimeTouch),
        Touch::Detected(Source::EnvOverride),
        Touch::Detected(Source::SteamDeckProfile),
        Touch::ConfirmedAbsent(Absent::SysfsInput),
        Touch::ConfirmedAbsent(Absent::EnvOverride),
        Touch::Unavailable(TouchReason::PermissionDenied),
        Touch::Unavailable(TouchReason::EmptyInventory),
        Touch::Unavailable(TouchReason::UnreadableCapabilities),
        Touch::Unavailable(TouchReason::NoProvider),
        Touch::Unavailable(TouchReason::ProbeDisabled),
    ];

    for lang in i18n::Lang::ALL {
        let not_detected = i18n::tr_for_language(lang, "Not detected");
        let unavailable = i18n::tr_for_language(lang, "Unavailable");
        let labels: Vec<String> = all_touch
            .iter()
            .map(|&state| touchscreen_diagnostic_value_for(lang, state))
            .collect();
        assert!(labels.iter().all(|s| !s.trim().is_empty()));
        // Every provenance state has a distinct diagnostic label.
        assert_eq!(
            labels.iter().collect::<std::collections::BTreeSet<_>>().len(),
            all_touch.len(),
            "duplicate touchscreen provenance labels for {lang:?}: {labels:?}"
        );
        // Pending and Unavailable variants must never collapse to Not detected.
        for (&state, label) in all_touch.iter().zip(&labels) {
            if matches!(state, Touch::Pending | Touch::Unavailable(_)) {
                assert!(
                    !label.starts_with(not_detected),
                    "{state:?} collapsed to Not detected for {lang:?}: {label}"
                );
            }
            if matches!(state, Touch::Unavailable(_)) {
                assert!(
                    label.starts_with(unavailable),
                    "{state:?} missing Unavailable prefix for {lang:?}: {label}"
                );
            }
        }
    }

    // Display diagnostic row uses only verified current output PPI, never stale startup PPI.
    let screen = egui::vec2(1920.0, 1080.0);
    let internal = Density::Verified(VerifiedOutputDensity {
        output: VerifiedOutputIdentity {
            generation: 1,
            connector: "DSI-1".into(),
            output_node: Some(10),
            mode_px: (1080, 1920),
            rotation: OutputRotation::Rotate90,
        },
        ppi: 367.0,
    });
    let external = Density::Verified(VerifiedOutputDensity {
        output: VerifiedOutputIdentity {
            generation: 2,
            connector: "HDMI-A-1".into(),
            output_node: Some(20),
            mode_px: (1920, 1080),
            rotation: OutputRotation::Normal,
        },
        ppi: 81.0,
    });
    let int_text = display_diagnostic_value_for(i18n::Lang::English, screen, 1.38, &internal);
    assert!(int_text.contains("367 PPI (DSI-1)"), "{int_text}");
    let ext_text = display_diagnostic_value_for(i18n::Lang::English, screen, 1.0, &external);
    assert!(ext_text.contains("81 PPI (HDMI-A-1)"), "{ext_text}");

    for reason in [
        DensityReason::MissingProvider,
        DensityReason::Pending,
        DensityReason::AmbiguousTopology,
        DensityReason::IdentityOrViewportMismatch,
        DensityReason::NoVerifiedEdid,
    ] {
        let text = display_diagnostic_value_for(
            i18n::Lang::English,
            screen,
            1.0,
            &Density::Unavailable(reason),
        );
        assert!(text.starts_with("1920×1080 · 100%"), "{text}");
        assert!(!text.contains("367"), "stale PPI leaked for {reason:?}: {text}");
        assert!(!text.contains("210"), "Deck estimate leaked for {reason:?}: {text}");
    }
}


#[cfg(test)]
mod m50q_wifi_card_receipt_tests {
    use super::*;

    fn fixture(scope: RadioSettingsVisit, now: Instant, ticket: u64) -> WifiCardAttempt {
        WifiCardAttempt { target: WifiOrigin::AccessPoint { bssid: "02:00:00:00:00:01".into(),
            ssid: "synthetic".into(), security: net_diag::WifiSecurity::Wpa2 },
            scope, ticket, scan_epoch: 4, before_receipt: 9, started: now, started_frame: 1 }
    }

    #[test]
    fn m50q_card_retires_on_unmatched_outcome_and_stays_retired_for_next_busy() {
        let scope = RadioSettingsVisit { page_epoch: 1, viewport: egui::ViewportId::ROOT,
            owner: Some(7), login_epoch: 3, online: true };
        let now = Instant::now();
        let attempt = fixture(scope, now, 41);
        assert!(!attempt.retired(scope, 4, 9, false, false, false, 1, now));
        assert!(!attempt.retired(scope, 4, 9, true, false, false, 2, now));
        assert!(attempt.retired(scope, 4, 9, false, false, false, 3, now));
        assert!(attempt.retired(scope, 4, 10, false, false, false, 3, now));
        assert!(!attempt.retired(scope, 4, 10, false, false, true, 3, now));
        assert!(attempt.retired(scope, 4, 9, true, true, false, 3, now));
        for changed in [RadioSettingsVisit { page_epoch: 2, ..scope },
            RadioSettingsVisit { login_epoch: 4, ..scope },
            RadioSettingsVisit { owner: Some(8), ..scope },
            RadioSettingsVisit { online: false, ..scope }]
        {
            assert!(attempt.retired(changed, 4, 9, true, false, false, 2, now));
        }
        assert!(attempt.retired(scope, 5, 9, true, false, false, 2, now));
        let successor = fixture(scope, now, 42);
        assert!(!successor.retired(scope, 4, 9, true, false, false, 4, now));
        assert!(successor.retired(scope, 4, 10, false, false, false, 5, now));
        assert!(!successor.retired(scope, 4, 10, false, false, true, 5, now));
    }
}
