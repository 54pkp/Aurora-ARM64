//! QAM per-application volume. A readback is an observation, not a CAS.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use std::time::{Duration, Instant};

use egui::Id;
use model::AppId;

use super::super::system::audio_mixer::{
    AppAudioStream, PulseAppIdentity, PulseChannelGains, PulseStreamReceipt, PulseStreamSample, PulseTrackOwner, PulseTrackFocus,
    WpctlStatusSnapshot, parse_pulse_stream_sample, set_stream_mute,
};
#[cfg(test)]
use super::super::system::audio_mixer::parse_pactl_list_sink_inputs;
use super::{DrawerRows, Step, level, qa_id};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) enum StreamBackend {
    PulseSinkInput,
    // Published only after collecting observed Pulse sink-input metadata.
    ObservedPulseSinkInput,
    WirePlumberNode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) struct AudioScope {
    pub(in crate::bigpicture) account: u64,
    pub(in crate::bigpicture) login: u64,
    pub(in crate::bigpicture) playing: Option<AppId>,
    pub(in crate::bigpicture) playing_revision: u64,
}

#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct Publication<'a> {
    pub(in crate::bigpicture) backend: StreamBackend,
    pub(in crate::bigpicture) owner: Option<AudioScope>,
    pub(in crate::bigpicture) streams: &'a [AppAudioStream],
}

/// Dedicated audio uses an actual local process lease, never a profile AppId.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ShortcutIdentity {
    owner: u64,
    launch_epoch: u64,
    key: Id,
    serial: u64,
    pid: u32,
    start_ticks: u64,
}

#[derive(Clone)]
enum ShortcutProof {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Live(crate::builtin::library::ShortcutRunLease),
    #[cfg(test)]
    Fixture(Arc<AtomicBool>),
}

#[derive(Clone)]
pub(super) struct ShortcutAuthority {
    identity: ShortcutIdentity,
    proof: ShortcutProof,
}

impl std::fmt::Debug for ShortcutAuthority {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_tuple("ShortcutAuthority").field(&self.identity).finish()
    }
}

impl PartialEq for ShortcutAuthority {
    fn eq(&self, other: &Self) -> bool { self.identity == other.identity }
}

impl ShortcutAuthority {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn from_lease(lease: crate::builtin::library::ShortcutRunLease) -> Self {
        let identity = ShortcutIdentity {
            owner: lease.owner, launch_epoch: lease.launch_epoch, key: lease.key,
            serial: lease.serial, pid: lease.pid, start_ticks: lease.start_ticks,
        };
        Self { identity, proof: ShortcutProof::Live(lease) }
    }

    pub(super) fn identity(&self) -> ShortcutIdentity { self.identity }

    fn is_live(&self) -> bool {
        match &self.proof {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            ShortcutProof::Live(lease) => lease.is_live(),
            #[cfg(test)]
            ShortcutProof::Fixture(live) => live.load(Ordering::Acquire),
            // No live shortcut proof variant exists outside the native
            // target and synthetic tests. A reference cannot grant authority.
            #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
            _ => false,
        }
    }

    fn matches_scope(&self, owner: Option<AudioScope>) -> bool {
        let key = self.identity;
        key.owner != 0 && key.launch_epoch != 0 && key.serial != 0
            && key.pid > 1 && key.start_ticks != 0
            && owner.is_some_and(|scope| scope.account == key.owner
                && scope.login == key.launch_epoch && scope.playing.is_none())
    }
}

#[derive(Clone, Debug, PartialEq)]
enum BindingKind {
    Mixer,
    Steam(AppId),
    Shortcut(ShortcutAuthority),
}

impl BindingKind {
    fn steam_game(&self) -> Option<AppId> {
        match self { Self::Steam(id) => Some(*id), _ => None }
    }

    fn is_live(&self) -> bool {
        match self { Self::Shortcut(authority) => authority.is_live(), _ => true }
    }
}

#[derive(Clone, Debug)]
struct Binding {
    kind: BindingKind,
    owner: Option<AudioScope>,
    numeric_id: u32,
    receipt: PulseStreamReceipt,
    app_id: Option<AppId>,
    app_name: String,
    binary_name: String,
    app_identity: PulseAppIdentity,
    launch_observation: Option<LaunchObservation>,
    // Only the independent multi-process entry can attach a complete typed
    // inventory and its separately observed managed-launch proof.
    multi_cohort:Option<Arc<MultiCohort>>,
    multi_observation:Option<MultiLaunchObservation>,
}

impl PartialEq for Binding {
    fn eq(&self, rhs: &Self) -> bool {
        self.owner == rhs.owner
            && self.kind == rhs.kind
            && self.numeric_id == rhs.numeric_id
            && self.receipt.same_track(rhs.receipt)
            && self.app_id == rhs.app_id
            && self.app_name == rhs.app_name
            && self.binary_name == rhs.binary_name
            && self.app_identity == rhs.app_identity
            && self.multi_cohort==rhs.multi_cohort
    }
}

fn numeric_id(value: &str) -> Option<u32> {
    (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn has_label(stream: &AppAudioStream) -> bool {
    let label = stream.app_name.trim();
    !label.is_empty() && label != "Unknown App" && !stream.app_name.chars().any(char::is_control)
}

fn transient_source(stream: &AppAudioStream) -> bool {
    [&stream.app_name, &stream.binary_name].into_iter().any(|name| {
        let base = name.trim().rsplit(['/', '\\']).next().unwrap_or("");
        ["pw-play", "pw-cat", "paplay", "aplay", "canberra-gtk-play"]
            .iter().any(|known| base.eq_ignore_ascii_case(known))
    })
}

impl StreamBackend {
    fn is_pulse(self) -> bool {
        matches!(self, Self::PulseSinkInput | Self::ObservedPulseSinkInput)
    }
}

// Never offer a launcher/system stream as a substitute for a running game.
// An unnamed or transient same-game contender still makes the game shortcut
// ambiguous: this differs from choosing a specific row in the full mixer.
fn game_candidate(stream:&AppAudioStream,game:AppId)->bool {
    stream.app_id==Some(game)||stream.pulse_receipt.is_some_and(|r|r.game==Some(game))
}

fn display(playing: Option<AppId>, latest: Publication<'_>) -> Option<&AppAudioStream> {
    let game = playing.filter(|id| *id != 0)?;
    let mut candidates = latest.streams.iter().filter(|s|game_candidate(s,game));
    candidates.next().filter(|s| has_label(s) && !transient_source(s) && candidates.next().is_none())
}

/// Multiple dedicated rows are only possible for one observed secure process
/// incarnation. Keep malformed competitors in the candidate set; neither a
/// label nor a client-reported PID grants another track authority.
fn secure_cohort<'a>(
    candidates: Vec<&'a AppAudioStream>,
    latest: Publication<'a>,
    required_birth: Option<(u32, u64)>,
) -> Option<Vec<&'a AppAudioStream>> {
    let tracks = secure_cohort_identity(candidates, latest, required_birth)?;
    tracks.iter().all(|stream| stream.observed_pulse_volume().is_some()).then_some(tracks)
}

fn secure_cohort_identity<'a>(
    mut candidates: Vec<&'a AppAudioStream>,
    latest: Publication<'a>,
    required_birth: Option<(u32, u64)>,
) -> Option<Vec<&'a AppAudioStream>> {
    if latest.backend != StreamBackend::ObservedPulseSinkInput || candidates.len() < 2 {
        return None;
    }
    let mut common = None;
    for stream in &candidates {
        let receipt = stream.pulse_receipt?;
        let proof = receipt.track_owner?;
        let pid = stream.secure_pid.filter(|pid| *pid > 1)?;
        let id = numeric_id(&stream.stream_id)?;
        if receipt.secure_pid != Some(pid) || receipt.process_pid != Some(pid)
            || proof.process_start == 0 || proof.daemon_cookie == 0 || proof.sink_serial == 0
            || receipt.serial == 0 || stream.stream_id != id.to_string()
            || required_birth.is_some_and(|birth| birth != (pid, proof.process_start))
            || !has_label(stream) || transient_source(stream)
            || latest.streams.iter().filter(|s| numeric_id(&s.stream_id) == Some(id)).count() != 1
            || latest.streams.iter().filter(|s| s.pulse_receipt.is_some_and(|r| r.serial == receipt.serial)).count() != 1
        {
            return None;
        }
        let identity = (pid, proof.process_start, proof.daemon_cookie);
        if common.replace(identity).is_some_and(|prior| prior != identity) {
            return None;
        }
    }
    candidates.sort_by_key(|stream| numeric_id(&stream.stream_id));
    Some(candidates)
}

fn steam_cohort(game: AppId, latest: Publication<'_>) -> Option<Vec<&AppAudioStream>> {
    secure_cohort(steam_cohort_candidates(game, latest)?, latest, None)
}

fn steam_cohort_candidates(game: AppId, latest: Publication<'_>) -> Option<Vec<&AppAudioStream>> {
    if game == 0 || !latest.owner.is_some_and(|scope| scope.account != 0
        && scope.login != 0 && scope.playing == Some(game))
    {
        return None;
    }
    let candidates: Vec<_> = latest.streams.iter().filter(|s|game_candidate(s,game)).collect();
    if candidates.iter().any(|s| !s.pulse_receipt.is_some_and(|r| r.game == Some(game))) {
        return None;
    }
    Some(candidates)
}

/// A torn gain value never grants a lone writable target. Admit a separate,
/// same-process/daemon/route display population with independently observed
/// values. Full gain cohorts (including multi-process writes) stay unchanged.
fn steam_partial_readback(game: AppId, latest: Publication<'_>) -> Option<Vec<&AppAudioStream>> {
    let tracks = secure_cohort_identity(steam_cohort_candidates(game, latest)?, latest, None)?;
    let first = tracks.first()?.pulse_receipt?;
    let route = (first.sink, first.track_owner?.sink_serial);
    (tracks.iter().any(|track| track.observed_pulse_volume().is_none())
        && tracks.iter().any(|track| track.observed_pulse_volume().is_some()
            || track.observed_pulse_mute().is_some())
        && tracks.iter().all(|track| track.app_id == Some(game)
            && track.pulse_receipt.is_some_and(|r|
                r.track_owner.is_some_and(|p| (r.sink, p.sink_serial) == route))))
        .then_some(tracks)
}

// Keep the original same-process selector unchanged. A second, explicitly
// independently verified entry may group distinct process births belonging
// to the *same current managed Steam launch*, never by names or raw AppId.
const MAX_MULTI_PROCESSES:usize=16; // the existing Pulse process-proof budget

#[derive(Clone,Debug)]
struct CohortMember {
    numeric_id:u32,
    receipt:PulseStreamReceipt,
    app_identity: PulseAppIdentity,
}
impl PartialEq for CohortMember {
    fn eq(&self,other:&Self)->bool {
        self.numeric_id==other.numeric_id && self.receipt.same_track(other.receipt)
            && self.app_identity == other.app_identity
    }
}

#[derive(Clone,Debug,PartialEq)]
struct MultiCohort {
    scope:AudioScope,
    game:AppId,
    members:Vec<CohortMember>,
    launches:Vec<SteamLaunch>,
}
impl MultiCohort {
    fn verified(&self)->bool {
        !self.launches.is_empty() && self.launches.len()<=MAX_MULTI_PROCESSES
            && self.launches.iter().all(|launch|launch.verified())
    }
}

/// Structural candidates only. No permission or process readback is obtained
/// here; every distinct process in this exact set must pass the existing
/// managed-launch verifier before painting a value or issuing a write.
fn steam_multi_candidates(game:AppId, latest:Publication<'_>)->Option<(Vec<&AppAudioStream>,Arc<MultiCohort>)> {
    let scope=latest.owner?;
    if latest.backend!=StreamBackend::ObservedPulseSinkInput || game==0 || scope.account==0
        || scope.login==0||scope.playing_revision==0||scope.playing!=Some(game) {return None;}
    let mut tracks:Vec<_>=latest.streams.iter().filter(|stream|game_candidate(stream,game)).collect();
    if tracks.len()<2{return None;}
    let mut daemon=None;
    let mut processes=BTreeMap::new();
    let mut member_ids=BTreeMap::<u32,usize>::new();
    let mut member_serials=BTreeMap::<u64,usize>::new();
    for stream in latest.streams {
        if let Some(id)=numeric_id(&stream.stream_id){*member_ids.entry(id).or_default()+=1;}
        if let Some(receipt)=stream.pulse_receipt{*member_serials.entry(receipt.serial).or_default()+=1;}
    }
    let mut members=Vec::with_capacity(tracks.len());
    for stream in &tracks {
        let receipt=stream.pulse_receipt?;
        let proof=receipt.track_owner?;
        let process=receipt.secure_process()?;
        let id=numeric_id(&stream.stream_id)?;
        if receipt.game!=Some(game)||stream.app_id!=Some(game)||stream.secure_pid!=Some(process.0)
            || !has_label(stream)||transient_source(stream)||stream.observed_pulse_volume().is_none()
            || stream.stream_id!=id.to_string()
            || member_ids.get(&id)!=Some(&1)||member_serials.get(&receipt.serial)!=Some(&1)
            || daemon.replace(proof.daemon_cookie).is_some_and(|old|old!=proof.daemon_cookie)
            || processes.insert(process.0,process.1).is_some_and(|old|old!=process.1) {
            return None;
        }
        if processes.len()>MAX_MULTI_PROCESSES{return None;}
        members.push(CohortMember{numeric_id:id,receipt,app_identity:stream.app_identity.clone()});
    }
    if processes.len()<2{return None;} // existing one-process cohort owns this
    members.sort_by_key(|member|member.numeric_id);
    tracks.sort_by_key(|stream| {
        let process=stream.pulse_receipt.and_then(PulseStreamReceipt::secure_process);
        (process,numeric_id(&stream.stream_id))
    });
    let launches=processes.into_iter().map(|process|SteamLaunch{scope,app:game,process}).collect();
    Some((tracks,Arc::new(MultiCohort{scope,game,members,launches})))
}

fn shortcut_cohort(identity: ShortcutIdentity, latest: Publication<'_>) -> Option<Vec<&AppAudioStream>> {
    if latest.streams.iter().any(|stream| stream.secure_pid == Some(0)) {
        return None;
    }
    let candidates = latest.streams.iter().filter(|stream| {
        stream.secure_pid == Some(identity.pid)
            || (stream.secure_pid.is_none()
                && stream.pulse_receipt.is_some_and(|r| r.process_pid == Some(identity.pid)))
    }).collect();
    secure_cohort(candidates, latest, Some((identity.pid, identity.start_ticks)))
}

/// Preserve all competing rows and never interpret an unproven legacy
/// default as a value. The same shared parser now vouches per stream, so an
/// unrelated unreadable stream cannot block a known, exact mixer target.
#[cfg(test)]
fn parse_observed_pulse_streams(raw: &str) -> Vec<AppAudioStream> {
    parse_pulse_stream_sample(raw).streams
}

impl Binding {
    fn steam_launch(&self) -> Option<SteamLaunch> {
        SteamLaunch::for_track(self.owner?, self.kind.steam_game()?, self.receipt)
    }

    fn current_launch_verified(&self) -> bool {
        if let Some(cohort)=self.multi_cohort.as_ref(){return cohort.verified();}
        self.kind.steam_game().is_none()
            || (cfg!(test) && self.owner.is_none())
            || self.steam_launch().is_some_and(SteamLaunch::verified)
    }

    fn cached_launch_verified(&self, now: Instant) -> bool {
        if let Some(cohort)=self.multi_cohort.as_ref(){
            return self.multi_observation.as_ref().is_some_and(|proof|proof.permits(cohort,now));
        }
        self.kind.steam_game().is_none()
            || self.steam_launch().zip(self.launch_observation)
                .is_some_and(|(launch, observation)| observation.permits(launch, now))
    }

    fn row_key(&self) -> String {
        let key = self.native_row_key();
        if self.app_identity.is_empty() { key } else { format!("{key}:app:{:?}", self.app_identity) }
    }

    fn native_row_key(&self) -> String {
        // Preserve navigation only for a current positively observed same
        // track that moves to another sink. Binding::eq and every write/readback
        // still use the exact old route, including sink serial and generation.
        if let Some(track)=self.receipt.focus_identity(){
            return format!("app-volume:{:?}:{:?}:{}:{:?}",self.owner,self.kind,self.numeric_id,track);
        }
        // Legacy synthetic/unproven rows cannot use route-independent IDs.
        format!(
            "app-volume:{:?}:{:?}:{}:{}:{}:{:?}:{:?}:{:?}:{:?}:{}:{}:{}:{}",
            self.owner,
            self.kind,
            self.numeric_id,
            self.receipt.serial,
            self.receipt.sink,
            self.receipt.process_pid,
            self.receipt.secure_pid,
            self.receipt.track_owner,
            self.app_id,
            self.app_name.len(),
            self.app_name,
            self.binary_name.len(),
            self.binary_name,
        )
    }

    fn row_id(&self) -> Id {
        qa_id(&self.row_key())
    }

    fn verified_stream<'a>(&self, latest: Publication<'a>) -> Option<&'a AppAudioStream> {
        if !latest.backend.is_pulse()
            || (self.owner.is_some() && latest.backend != StreamBackend::ObservedPulseSinkInput)
            || latest.owner != self.owner
            || (self.owner.is_none() && !cfg!(test))
            || self.owner.is_some_and(|owner| {
                owner.account == 0 || owner.login == 0
                    || self.receipt.track_owner.is_none()
                    || self.receipt.process_pid.is_none()
                    || self.kind.steam_game().is_some_and(|game| owner.playing != Some(game)
                        || self.receipt.secure_process().is_none())
            })
        {
            return None;
        }
        let mut matching_id = latest.streams.iter()
            .filter(|s| numeric_id(&s.stream_id) == Some(self.numeric_id));
        let stream = matching_id.next()?;
        if matching_id.next().is_some()
            || stream.stream_id != self.numeric_id.to_string()
            || !stream.pulse_receipt.is_some_and(|seen| self.receipt.same_track(seen))
            || stream.app_id != self.app_id
            || stream.app_name != self.app_name
            || stream.binary_name != self.binary_name
            || stream.app_identity != self.app_identity
            || !has_label(stream)
            || transient_source(stream)
            || self.kind.steam_game().is_some_and(|game| {
                self.receipt.game != Some(game)
                    || !if let Some(cohort)=self.multi_cohort.as_ref(){
                        steam_multi_candidates(game,latest).is_some_and(|(tracks,current)|
                            current.as_ref()==cohort.as_ref() && tracks.iter().any(|selected|std::ptr::eq(*selected,stream)))
                    }else{
                        display(Some(game), latest).is_some_and(|selected| std::ptr::eq(selected, stream))
                            || steam_cohort(game, latest).is_some_and(|tracks|
                                tracks.iter().any(|selected| std::ptr::eq(*selected, stream)))
                    }
            })
            || latest.streams.iter().filter(|s| {
                s.pulse_receipt.is_some_and(|r| r.serial == self.receipt.serial)
            }).count() != 1
        {
            return None;
        }
        if let BindingKind::Shortcut(authority) = &self.kind {
            if !authority.is_live() || !authority.matches_scope(latest.owner)
                || !(shortcut_stream(authority.identity, latest)
                    .is_some_and(|selected| std::ptr::eq(selected, stream))
                    || shortcut_cohort(authority.identity, latest).is_some_and(|tracks|
                        tracks.iter().any(|selected| std::ptr::eq(*selected, stream))))
            {
                return None;
            }
        }
        Some(stream)
    }
}

/// Count competitors before checking label, gain, serial or birth. Even a
/// malformed same-process second stream cannot disappear from the selection.
/// A self-reported PID cannot grant authority, only make us conservative.
fn shortcut_stream(identity: ShortcutIdentity, latest: Publication<'_>) -> Option<&AppAudioStream> {
    if latest.backend != StreamBackend::ObservedPulseSinkInput
        || latest.streams.iter().any(|stream| stream.secure_pid == Some(0))
    {
        return None;
    }
    let mut matches = latest.streams.iter().filter(|stream| {
        stream.secure_pid == Some(identity.pid)
            || (stream.secure_pid.is_none()
                && stream.pulse_receipt.is_some_and(|receipt| receipt.process_pid == Some(identity.pid)))
    });
    let stream = matches.next()?;
    if matches.next().is_some() || stream.secure_pid != Some(identity.pid)
        || !has_label(stream) || transient_source(stream)
    {
        return None;
    }
    let receipt = stream.pulse_receipt?;
    let proof = receipt.track_owner?;
    (receipt.secure_pid == Some(identity.pid) && receipt.process_pid == Some(identity.pid)
        && proof.process_start == identity.start_ticks
        && proof.daemon_cookie != 0 && proof.sink_serial != 0 && receipt.serial != 0
        && stream.observed_pulse_volume().is_some())
        .then_some(stream)
}

fn select_shortcut(authority: &ShortcutAuthority, latest: Publication<'_>) -> Option<Binding> {
    if !authority.matches_scope(latest.owner) { return None; }
    let stream = shortcut_stream(authority.identity, latest)?;
    select_bound(BindingKind::Shortcut(authority.clone()), latest, stream)
}

fn select(playing: Option<AppId>, latest: Publication<'_>) -> Option<Binding> {
    select_stream(playing, latest, display(playing, latest)?)
}

fn select_stream(
    playing: Option<AppId>,
    latest: Publication<'_>,
    stream: &AppAudioStream,
) -> Option<Binding> {
    select_bound(playing.map_or(BindingKind::Mixer, BindingKind::Steam), latest, stream)
}

fn select_bound(
    kind: BindingKind,
    latest: Publication<'_>,
    stream: &AppAudioStream,
) -> Option<Binding> {
    select_bound_cohort(kind,latest,stream,None)
}

fn select_bound_cohort(
    kind:BindingKind,latest:Publication<'_>,stream:&AppAudioStream,multi_cohort:Option<Arc<MultiCohort>>,
)->Option<Binding>{
    let binding = binding_for_row(kind, latest, stream, multi_cohort)?;
    // The receipt identifies a track, but does not certify either editable
    // value. The game shortcut is gain-only; the full mixer can also admit
    // a mute-only row, never one where both observations are unknown.
    // Read capabilities from the verified *current* row, not the argument
    // that was used to construct the selection.
    let observed = binding.verified_stream(latest)?;
    let gain = observed.observed_pulse_volume().is_some();
    let mute = observed.observed_pulse_mute().is_some();
    // W33 moved selection into select_bound: neither dedicated Steam nor
    // native local shortcut can derive gain authority from a mute-only row.
    if !gain && (!matches!(&binding.kind, BindingKind::Mixer) || !mute) {
        return None;
    }
    Some(binding)
}

fn binding_for_row(
    kind: BindingKind, latest: Publication<'_>, stream: &AppAudioStream,
    multi_cohort: Option<Arc<MultiCohort>>,
) -> Option<Binding> {
    let receipt = stream.pulse_receipt?;
    if !has_label(stream) || kind.steam_game().is_some_and(|id| receipt.game != Some(id)) {
        return None;
    }
    Some(Binding {
        kind, owner: latest.owner, numeric_id: numeric_id(&stream.stream_id)?,
        receipt, app_id: stream.app_id, app_name: stream.app_name.clone(),
        binary_name: stream.binary_name.clone(), app_identity: stream.app_identity.clone(),
        launch_observation: None, multi_cohort, multi_observation: None,
    })
}

#[derive(Clone, Copy)]
enum Gesture {
    Pad {
        previous: Option<Id>,
        current: Option<Id>,
    },
    Pointer {
        pressed: bool,
        down: bool,
        released: bool,
        captured: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) enum TrackChange {
    Volume(u8),
    Mute { was: bool, set: bool },
}

/// A relative step is based on what the user actually saw, whereas a
/// directed pointer has an absolute position. Neither may outlive a change
/// of mute observation while waiting for the fresh worker sample.
#[derive(Clone, Copy, Debug)]
struct GainBasis {
    painted: u8,
    mute: Option<bool>,
    relative: bool,
}

impl GainBasis {
    fn matches(self, gain: u8, mute: Option<bool>) -> bool {
        self.mute == mute && (!self.relative || self.painted == gain)
    }
}

#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct Intent {
    binding: Binding,
    visit: Arc<AtomicBool>,
    owner_lease: Option<Arc<AtomicBool>>,
    write_evidence: Option<Arc<TrackWriteEvidence>>,
    gain_basis: Option<GainBasis>,
    visible_lease: Option<Arc<AtomicBool>>,
    change: TrackChange,
}

/// One admission owns one write and its independent native readback. Neither
/// a successful command exit nor an aggregate percentage alone is proof.
#[derive(Debug)]
struct TrackWriteEvidence {
    request_id: u64,
    generation: u64,
    started: AtomicBool,
    proof: OnceLock<TrackWriteProof>,
    publication: OnceLock<bool>,
}

#[derive(Debug)]
struct TrackWriteProof {
    id: String,
    track: PulseStreamReceipt,
    app_identity: PulseAppIdentity,
    change: TrackChange,
    expected: Option<PulseChannelGains>,
    readback: Option<PulseChannelGains>,
    before_mute: Option<bool>,
    levels: (Option<u8>, Option<bool>),
}

/// Row identity for a display-only terminal receipt notice. Never carries
/// write authority or a process/route lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct TrackNoteIdentity {
    pub(in crate::bigpicture) numeric_id: u32,
    pub(in crate::bigpicture) serial: u64,
    pub(in crate::bigpicture) sink: u32,
    // Focus follows a live track across routes; its terminal notice must not.
    sink_serial: Option<u64>,
    pub(in crate::bigpicture) focus: Option<PulseTrackFocus>,
    pub(in crate::bigpicture) app_identity: PulseAppIdentity,
    pub(in crate::bigpicture) app_id: Option<AppId>,
    pub(in crate::bigpicture) app_name: String,
    pub(in crate::bigpicture) binary_name: String,
}

impl TrackNoteIdentity {
    pub(in crate::bigpicture) fn matches_publication(&self, latest: Publication<'_>) -> bool {
        if latest.backend != StreamBackend::ObservedPulseSinkInput {
            return false;
        }
        let mut matches = latest.streams.iter()
            .filter(|s| numeric_id(&s.stream_id) == Some(self.numeric_id));
        let Some(stream) = matches.next() else { return false };
        if matches.next().is_some()
            || stream.stream_id != self.numeric_id.to_string()
            || stream.app_identity != self.app_identity
            || stream.app_id != self.app_id
            || stream.app_name != self.app_name
            || stream.binary_name != self.binary_name
            || latest.streams.iter().filter(|s| {
                s.pulse_receipt.is_some_and(|r| r.serial == self.serial)
            }).count() != 1
        {
            return false;
        }
        let Some(receipt) = stream.pulse_receipt else { return false };
        receipt.serial == self.serial
            && receipt.sink == self.sink
            && receipt.track_owner.map(|owner| owner.sink_serial) == self.sink_serial
            && self.focus.is_some_and(|expected| receipt.focus_identity() == Some(expected))
    }
}

pub(in crate::bigpicture) const MIXER_TERMINAL_NOTE_TTL: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum MixerTerminalKind {
    TimedOut,
    Unconfirmed,
    SourceChanged,
}

impl MixerTerminalKind {
    pub(in crate::bigpicture) fn label(self) -> &'static str {
        match self {
            Self::TimedOut => super::t!("Audio change timed out."),
            Self::Unconfirmed => super::t!("Audio change not confirmed."),
            Self::SourceChanged => super::t!("Audio source changed."),
        }
    }
}

/// Display-only bounded terminal notice scoped to account, visit, global route
/// cutover revision, request ID, and exact row identity. Carries zero write
/// permission and survives a temporary `publication == None` sample clear until
/// the exact row re-reads, expires, leaves/changes, or scope/visit/route ends.
#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct MixerTerminalNote {
    owner: AudioScope,
    visit: Arc<AtomicBool>,
    global_route_revision: u64,
    receipt_ceiling: Option<u64>,
    row: TrackNoteIdentity,
    kind: MixerTerminalKind,
    expires_at: Instant,
}

impl MixerTerminalNote {
    pub(in crate::bigpicture) fn new(
        owner: AudioScope,
        visit: Arc<AtomicBool>,
        global_route_revision: u64,
        request_id: u64,
        row: TrackNoteIdentity,
        kind: MixerTerminalKind,
        now: Instant,
    ) -> Option<Self> {
        Self::with_receipt_ceiling(owner, visit, global_route_revision, Some(request_id), row, kind, now)
    }

    // No accepted request ID exists for synchronous RejectedStale. Bound
    // this display-only note to the last actual observed receipt watermark,
    // never fabricate a successful admission or inherit a different row.
    pub(in crate::bigpicture) fn refused(
        owner: AudioScope,
        visit: Arc<AtomicBool>,
        global_route_revision: u64,
        latest_receipt_id: Option<u64>,
        row: TrackNoteIdentity,
        now: Instant,
    ) -> Option<Self> {
        Self::with_receipt_ceiling(owner, visit, global_route_revision, latest_receipt_id,
            row, MixerTerminalKind::SourceChanged, now)
    }

    fn with_receipt_ceiling(
        owner: AudioScope,
        visit: Arc<AtomicBool>,
        global_route_revision: u64,
        receipt_ceiling: Option<u64>,
        row: TrackNoteIdentity,
        kind: MixerTerminalKind,
        now: Instant,
    ) -> Option<Self> {
        if owner.account == 0 || owner.login == 0 || !visit.load(Ordering::Acquire) {
            return None;
        }
        Some(Self {
            owner,
            visit,
            global_route_revision,
            receipt_ceiling,
            row,
            kind,
            expires_at: now.checked_add(MIXER_TERMINAL_NOTE_TTL)?,
        })
    }

    #[cfg(test)]
    pub(in crate::bigpicture) fn request_id(&self) -> u64 { self.receipt_ceiling.expect("accepted receipt fixture") }

    pub(in crate::bigpicture) fn kind(&self) -> MixerTerminalKind { self.kind }

    // This is only text. A multi-row panel must not make an old stream's
    // terminal error look like the last/new stream's error.
    pub(super) fn mixer_label(&self, latest: Option<Publication<'_>>) -> String {
        if let Some(latest) = latest && self.row.matches_publication(latest) {
            let tracks = active_tracks(latest);
            if tracks.len() > 1 {
                let labels = mixer_track_labels(&tracks);
                if let Some((_, label)) = tracks.into_iter().zip(labels)
                    .find(|(stream, _)| numeric_id(&stream.stream_id) == Some(self.row.numeric_id))
                {
                    return format!("{label}: {}", self.kind.label());
                }
            }
        }
        self.kind.label().to_owned()
    }

    pub(in crate::bigpicture) fn valid(
        &self,
        owner: Option<AudioScope>,
        visit: Option<&Arc<AtomicBool>>,
        global_route_revision: u64,
        latest_receipt_id: Option<u64>,
        publication: Option<Publication<'_>>,
        now: Instant,
    ) -> bool {
        if now >= self.expires_at
            || owner != Some(self.owner)
            || global_route_revision != self.global_route_revision
            || !self.visit.load(Ordering::Acquire)
            || !visit.is_some_and(|live| Arc::ptr_eq(live, &self.visit))
            || latest_receipt_id.is_some_and(|id| self.receipt_ceiling.is_none_or(|ceiling| id > ceiling))
        {
            return false;
        }
        match publication {
            None => true,
            Some(latest) => self.row.matches_publication(latest),
        }
    }
}

impl Intent {
    fn track_id(&self) -> Id {
        self.binding.row_id()
    }

    pub(in crate::bigpicture) fn numeric_id(&self) -> u32 {
        self.binding.numeric_id
    }

    pub(in crate::bigpicture) fn note_identity(&self) -> TrackNoteIdentity {
        TrackNoteIdentity {
            numeric_id: self.binding.numeric_id,
            serial: self.binding.receipt.serial,
            sink: self.binding.receipt.sink,
            sink_serial: self.binding.receipt.track_owner.map(|owner| owner.sink_serial),
            focus: self.binding.receipt.focus_identity(),
            app_identity: self.binding.app_identity.clone(),
            app_id: self.binding.app_id,
            app_name: self.binding.app_name.clone(),
            binary_name: self.binding.binary_name.clone(),
        }
    }

    #[cfg(test)]
    pub(in crate::bigpicture) fn mixer_probe_fixture(latest: Publication<'_>, change: TrackChange) -> Self {
        Self {
            binding: select_stream(None, latest, &latest.streams[0]).unwrap(),
            visit: Arc::new(AtomicBool::new(true)), gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change,
        }
    }

    #[cfg(test)]
    pub(super) fn receipt_fixture() -> Self {
        let stream = tests::stream("41", "Fixture", Some(42), 26);
        let binding = select(Some(42), tests::pulse(std::slice::from_ref(&stream))).unwrap();
        Self {
            binding, visit: Arc::new(AtomicBool::new(true)), gain_basis: None, owner_lease: None, write_evidence: None,
            visible_lease: Some(Arc::new(AtomicBool::new(true))), change: TrackChange::Volume(31),
        }
    }

    pub(in crate::bigpicture) fn authorize<'a>(
        &self,
        latest: Publication<'a>,
    ) -> Option<(&'a str, TrackChange)> {
        // Admission runs on the UI thread under the controls shared lock.
        // It may consume a recent exact witness, but never walk /proc.
        #[cfg(not(test))]
        { self.authorize_cached_at(latest, Instant::now()) }
        #[cfg(test)]
        { self.authorize_with(latest, self.binding.current_launch_verified()) }
    }

    fn authorize_cached_at<'a>(
        &self, latest: Publication<'a>, now: Instant,
    ) -> Option<(&'a str, TrackChange)> {
        self.authorize_with(latest, self.binding.cached_launch_verified(now))
    }

    fn authorize_with<'a>(
        &self, latest: Publication<'a>, launch_ok: bool,
    ) -> Option<(&'a str, TrackChange)> {
        if !self.active() || !launch_ok {
            return None;
        }
        let stream = self.binding.verified_stream(latest)?;
        match self.change {
            TrackChange::Volume(_) => {
                let gain = stream.observed_pulse_volume()?;
                let matches = self.gain_basis.map_or(cfg!(test), |basis| {
                    basis.matches(gain, stream.observed_pulse_mute())
                });
                matches.then_some((stream.stream_id.as_str(), self.change))
            }
            TrackChange::Mute { was, .. }
                if !matches!(&self.binding.kind, BindingKind::Mixer)
                    || stream.observed_pulse_mute() != Some(was) => None,
            _ => Some((stream.stream_id.as_str(), self.change)),
        }
    }

    // Receipt observation only; this cannot grant admission or a write.
    // The gate's current row lease is checked by the caller separately.
    pub(super) fn matches_current_track(&self, latest: Publication<'_>) -> bool {
        self.active() && self.binding.verified_stream(latest).is_some()
    }

    pub(in crate::bigpicture) fn owner(&self) -> Option<AudioScope> {
        self.binding.owner
    }

    pub(in crate::bigpicture) fn bind_owner_lease(&mut self, lease: Arc<AtomicBool>) {
        self.owner_lease = Some(lease);
    }

    /// Bind a new receipt to the exact copy admitted by Controls, not to all
    /// gestures for this row. Cloning that admitted intent shares only its proof.
    pub(in crate::bigpicture) fn bind_write_evidence(&mut self, request_id: u64, generation: u64) {
        self.write_evidence = Some(Arc::new(TrackWriteEvidence {
            request_id, generation, started: AtomicBool::new(false), proof: OnceLock::new(),
            publication: OnceLock::new(),
        }));
    }

    pub(in crate::bigpicture) fn write_publication_priority(&self) -> Option<PulsePriority> {
        let evidence = self.write_evidence.as_ref()?;
        Some(PulsePriority::ConfirmWrite {
            index: self.binding.numeric_id,
            original: self.binding.receipt,
            probe: TrackPublicationProbe(Arc::clone(evidence)),
        })
    }

    pub(in crate::bigpicture) fn confirms_write(
        &self,
        request_id: u64,
        generation: u64,
        id: &str,
        track: PulseStreamReceipt,
        app_identity: &PulseAppIdentity,
        change: TrackChange,
        before: (Option<u8>, Option<bool>),
        levels: (Option<u8>, Option<bool>),
    ) -> bool {
        self.active()
            && self.write_evidence.as_ref()
                .filter(|e| e.request_id == request_id && e.generation == generation
                    && e.publication.get() == Some(&true))
                .and_then(|e| e.proof.get()).is_some_and(|proof| {
                proof.id == id && proof.track.same_track(track)
                    && &proof.app_identity == app_identity
                    && proof.change == change
                    && proof.expected == proof.readback
                    && proof.before_mute == before.1
                    && proof.levels == levels
                    && match change {
                        TrackChange::Volume(_) => proof.expected.is_some() && levels.0.is_some()
                            && levels.1 == before.1,
                        TrackChange::Mute { set, .. } => levels.1 == Some(set) && levels.0 == before.0,
                    }
            })
    }

    fn active(&self) -> bool {
        self.visit.load(Ordering::Acquire)
            && self.owner_lease.as_ref().is_none_or(|lease| lease.load(Ordering::Acquire))
            && self.visible_lease.as_ref().is_none_or(|lease| lease.load(Ordering::Acquire))
            && self.binding.kind.is_live()
    }
}

/// The Pulse cookie is a server-incarnation observation, not a credential.
fn server_cookie(raw: &str) -> Option<u32> {
    let mut fields = raw.lines().filter_map(|line| line.trim().strip_prefix("Cookie:"));
    let (a,b) = fields.next()?.trim().split_once(':')?;
    if fields.next().is_some() || a.len() != 4 || b.len() != 4 {
        return None;
    }
    let cookie = (u32::from_str_radix(a,16).ok()? << 16) | u32::from_str_radix(b,16).ok()?;
    (cookie != 0).then_some(cookie)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn process_start(pid: u32, stat: &str) -> Option<u64> {
    let (prefix, fields) = stat.rsplit_once(") ")?;
    let (raw_pid, _) = prefix.split_once(" (")?;
    if numeric_id(raw_pid)? != pid {
        return None;
    }
    let mut fields = fields.split_whitespace();
    if !matches!(fields.next()?, "R" | "S" | "D" | "T" | "t" | "W" | "K" | "P" | "I") {
        return None;
    }
    fields.nth(18)?.parse::<u64>().ok().filter(|n| *n > 0)
}

fn probe_process_start(
    command: &mut impl FnMut(&str, &[&str]) -> Option<String>,
    pid: u32,
) -> Option<u64> {
    let path = format!("/proc/{pid}/stat");
    command("/usr/bin/cat", &[&path])
        .as_deref()
        .and_then(|stat| process_start(pid, stat))
}

fn sink_serials(raw: &str) -> BTreeMap<u32, u64> {
    let mut staging = BTreeMap::new();
    let mut claims = BTreeMap::new();
    let mut lines = raw.lines().peekable();
    let mut row = 0;
    while let Some(header) = lines.find_map(|line| line.strip_prefix("Sink #")) {
        row += 1;
        let mut serial = None;
        let mut saw_serial = false;
        while let Some(line) = lines.next_if(|line| !line.starts_with("Sink #")) {
            let Some(value) = line.trim().strip_prefix("object.serial = ") else { continue };
            let candidate = value.trim_matches('"').parse::<u64>().ok().filter(|n| *n != 0);
            if let Some(candidate) = candidate {
                // A torn row or a reused index cannot vouch for its own
                // route, but its observed claims still contest other rows.
                claims.entry(candidate).and_modify(|first| {
                    if *first != Some(row) { *first = None; }
                }).or_insert(Some(row));
            }
            serial = if saw_serial { None } else { candidate };
            saw_serial = true;
        }
        if let Some(id) = numeric_id(header.trim()) {
            staging.entry(id).and_modify(|prior| *prior = None).or_insert(serial.map(|s| (s, row)));
        }
    }
    staging.into_iter().filter_map(|(id, candidate)| {
        let (serial, row) = candidate?;
        (claims.get(&serial) == Some(&Some(row))).then_some((id, serial))
    }).collect()
}

/// Read-only scheduling hint for a focused or visibly displayed full-mixer
/// Pulse row that did not fit in the first 16 distinct-PID birth probes.
/// Carries zero write authority and never supplies a birth/owner proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct MixerProbeTarget {
    pub(in crate::bigpicture) index: u32,
    pub(in crate::bigpicture) serial: u64,
    pub(in crate::bigpicture) sink: u32,
    pub(in crate::bigpicture) pid: u32,
}

/// Structurally validated Pulse sink-input observation distinguishing a
/// confirmed silent/empty roster from a command failure or malformed reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PulseInventory {
    ConfirmedEmpty,
    Streams(Vec<AppAudioStream>),
    Unknown,
}

/// Map a validated Pulse inventory and an optional `wpctl status` read into the
/// four mixer roster states without merging confirmed-empty with unknown, and
/// without letting stale WirePlumber rows override a confirmed-empty Pulse read.
pub(in crate::bigpicture) fn resolve_mixer_inventory(
    pulse: PulseInventory,
    wpctl_snap: Option<WpctlStatusSnapshot>,
) -> (Vec<AppAudioStream>, Option<StreamBackend>) {
    match pulse {
        PulseInventory::Streams(streams) => (streams, Some(StreamBackend::ObservedPulseSinkInput)),
        PulseInventory::ConfirmedEmpty => (Vec::new(), Some(StreamBackend::ObservedPulseSinkInput)),
        PulseInventory::Unknown => {
            if let Some(snap) = wpctl_snap
                && !snap.streams.is_empty()
            {
                let fallback = snap
                    .streams
                    .into_iter()
                    .map(|st| AppAudioStream {
                        app_identity: Default::default(),
                        stream_id: st.id,
                        app_name: st.friendly_name,
                        binary_name: String::new(),
                        app_id: None,
                        secure_pid: None,
                        pulse_receipt: None,
                        volume_pct: st.volume_pct.unwrap_or(100),
                        muted: st.muted,
                    })
                    .collect();
                (fallback, Some(StreamBackend::WirePlumberNode))
            } else {
                (Vec::new(), None)
            }
        }
    }
}

/// A read scheduling hint only. The parser has already retired duplicate
/// indices/serials across the full inventory. Never carry an old birth into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PulsePriority {
    Playing(AudioScope),
    Confirm { index: u32, original: PulseStreamReceipt },
    /// Same read scheduling, additionally return private receipt evidence
    /// from the actual independently published native vector. The inventory
    /// remains truthful and unchanged even when that proof fails.
    ConfirmWrite { index: u32, original: PulseStreamReceipt, probe: TrackPublicationProbe },
    /// Visit-scoped full-mixer read-only hint. Any running game's birth
    /// reservation always runs first; visible/focused mixer rows use only the
    /// remaining slots within the same bounded 16-PID budget.
    MixerVisible {
        scope: AudioScope,
        targets: Vec<MixerProbeTarget>,
    },
}

/// Only the exact admitted intent can construct this read-only proof sink.
/// Comparing hints must not compare or transfer mutable proof contents.
#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct TrackPublicationProbe(Arc<TrackWriteEvidence>);

impl PartialEq for TrackPublicationProbe {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
}
impl Eq for TrackPublicationProbe {}

impl TrackPublicationProbe {
    fn observe(&self, sample: Option<&PulseStreamSample>) {
        let valid = self.0.proof.get().zip(sample).is_some_and(|(proof, sample)| {
            let mut rows = sample.streams.iter().filter(|r| r.stream_id == proof.id);
            let Some(row) = rows.next() else { return false };
            rows.next().is_none()
                && sample.streams.iter().filter(|r| r.pulse_receipt.is_some_and(|r| r.serial == proof.track.serial)).count() == 1
                && row.pulse_receipt.is_some_and(|r| proof.track.same_track(r))
                && row.app_identity == proof.app_identity
                && sample.gains.get(&proof.id) == proof.expected.as_ref()
                && (row.observed_pulse_volume(), row.observed_pulse_mute()) == proof.levels
        });
        // A failed publication cannot later be upgraded by another poll.
        let _ = self.0.publication.set(valid);
    }
}

fn playing_single_candidate(
    scope: AudioScope,
    streams: &[AppAudioStream],
    sinks: &BTreeMap<u32, u64>,
) -> Option<u32> {
    let game = scope.playing.filter(|id| *id != 0)?;
    if scope.account == 0 || scope.login == 0 || scope.playing_revision == 0 {
        return None;
    }
    let mut common = None;
    for row in streams.iter().filter(|row| game_candidate(row, game)) {
        let receipt = row.pulse_receipt?;
        let pid = receipt.secure_pid.filter(|pid| *pid > 1)?;
        if receipt.game != Some(game) || receipt.process_pid != Some(pid)
            || row.secure_pid != Some(pid) || !sinks.contains_key(&receipt.sink)
            || common.replace(pid).is_some_and(|previous| previous != pid)
        {
            return None;
        }
    }
    common
}

fn playing_candidates(
    scope: AudioScope,
    streams: &[AppAudioStream],
    sinks: &BTreeMap<u32, u64>,
) -> Vec<u32> {
    if let Some(pid) = playing_single_candidate(scope, streams, sinks) {
        return vec![pid];
    }
    let Some(game) = scope.playing.filter(|id| *id != 0) else { return Vec::new() };
    if scope.account == 0 || scope.login == 0 || scope.playing_revision == 0 {
        return Vec::new();
    }
    let mut pids = BTreeSet::new();
    for row in streams.iter().filter(|row| game_candidate(row, game)) {
        let Some(receipt) = row.pulse_receipt else { return Vec::new() };
        let Some(pid) = receipt.secure_pid.filter(|pid| *pid > 1) else { return Vec::new() };
        if receipt.game != Some(game) || row.app_id != Some(game) || receipt.process_pid != Some(pid)
            || row.secure_pid != Some(pid) || !sinks.contains_key(&receipt.sink)
            || !has_label(row) || transient_source(row) || !receipt.observed_gain
        {
            return Vec::new();
        }
        pids.insert(pid);
        if pids.len() > MAX_MULTI_PROCESSES {
            return Vec::new();
        }
    }
    if pids.len() > 1 {
        pids.into_iter().collect()
    } else {
        Vec::new()
    }
}

impl PulsePriority {
    fn ordered_candidates(&self, streams: &[AppAudioStream], cookie: u32, sinks: &BTreeMap<u32, u64>) -> Option<Vec<u32>> {
        match self {
            Self::Playing(scope) => {
                let pids = playing_candidates(*scope, streams, sinks);
                (!pids.is_empty()).then_some(pids)
            }
            Self::Confirm { index, original } | Self::ConfirmWrite { index, original, .. } => {
                let owner = original.track_owner?;
                let row = streams.iter().find(|row| numeric_id(&row.stream_id) == Some(*index))?;
                let expected = PulseStreamReceipt { track_owner: None, ..*original };
                if cookie != owner.daemon_cookie || sinks.get(&original.sink) != Some(&owner.sink_serial)
                    || !expected.same_track(row.pulse_receipt?)
                {
                    return None;
                }
                original.process_pid.map(|pid| vec![pid])
            }
            Self::MixerVisible { scope, targets } => {
                if scope.account == 0 || scope.login == 0 {
                    return None;
                }
                // Running-game reservation always takes precedence over full-mixer read-only hints.
                let mut ordered = playing_candidates(*scope, streams, sinks);
                for target in targets {
                    if ordered.len() >= MAX_MULTI_PROCESSES {
                        break;
                    }
                    if target.serial == 0 || target.pid <= 1 || !sinks.contains_key(&target.sink) {
                        continue;
                    }
                    let mut by_index = streams.iter()
                        .filter(|row| numeric_id(&row.stream_id) == Some(target.index));
                    let Some(row) = by_index.next() else { continue };
                    if by_index.next().is_some()
                        || row.stream_id != target.index.to_string()
                        || !has_label(row)
                        || transient_source(row)
                    {
                        continue;
                    }
                    let Some(receipt) = row.pulse_receipt else { continue };
                    let unique_serial = streams.iter()
                        .filter(|s| s.pulse_receipt.is_some_and(|r| r.serial == target.serial))
                        .count() == 1;
                    if unique_serial
                        && receipt.serial == target.serial
                        && receipt.sink == target.sink
                        && receipt.process_pid == Some(target.pid)
                        && receipt.secure_pid.is_none_or(|sp| sp == target.pid)
                        && (receipt.observed_gain || receipt.observed_mute.is_some())
                        && !ordered.contains(&target.pid)
                    {
                        ordered.push(target.pid);
                    }
                }
                (!ordered.is_empty()).then_some(ordered)
            }
        }
    }
}

fn pulse_sink_inputs_structure_valid(raw: &str, parsed: &PulseStreamSample) -> bool {
    if raw.len() > 4 * 1024 * 1024
        || raw.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return false;
    }
    if raw.trim().is_empty() {
        return true;
    }
    let mut blocks = 0_usize;
    let mut current_has_field = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Sink Input #") {
            let id = rest.trim();
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if blocks > 0 && !current_has_field {
                return false;
            }
            blocks += 1;
            current_has_field = false;
            continue;
        }
        if blocks == 0 {
            // Non-empty text before any `Sink Input #` header indicates an error
            // banner or corrupted stream rather than a valid Pulse list.
            return false;
        }
        if [
            "Driver:", "Owner Module:", "Client:", "Sink:", "Sample Specification:",
            "Channel Map:", "Format:", "Corked:", "Mute:", "Volume:", "Balance",
            "Base Volume:", "Buffer Latency:", "Sink Latency:", "Resample method:",
            "State:", "Properties:",
        ]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
        {
            current_has_field = true;
        }
    }
    if blocks == 0 || !current_has_field {
        return false;
    }
    !parsed.streams.is_empty() || raw.contains("aurora.accessibility.mono.")
}

enum PulseSampleOutcome {
    ConfirmedEmpty,
    Sample(PulseStreamSample),
    Unknown,
}

/// Capture inventory and proofs with explicit empty vs unknown distinction.
pub(in crate::bigpicture) fn observe_pulse_inventory(
    command: &mut impl FnMut(&str, &[&str]) -> Option<String>,
    priority: Option<PulsePriority>,
) -> PulseInventory {
    let probe = match priority.as_ref() {
        Some(PulsePriority::ConfirmWrite { probe, .. }) => Some(probe.clone()),
        _ => None,
    };
    let sampled = sample_pulse_inventory(command, None, false, priority);
    if let Some(probe) = probe {
        probe.observe(match &sampled {
            PulseSampleOutcome::Sample(sample) => Some(sample),
            _ => None,
        });
    }
    match sampled {
        PulseSampleOutcome::ConfirmedEmpty => PulseInventory::ConfirmedEmpty,
        PulseSampleOutcome::Sample(sample) => PulseInventory::Streams(sample.streams),
        PulseSampleOutcome::Unknown => PulseInventory::Unknown,
    }
}

/// Capture inventory and proofs; absent proofs leave rows readable but never writable.
/// Only the selected process set is re-probed on the command path. Snapshot process
/// reads are bounded; older/larger inventories remain visible without write proof.
#[cfg(test)]
pub(in crate::bigpicture) fn observe_pulse_tracks(
    command: &mut impl FnMut(&str, &[&str]) -> Option<String>,
    priority: Option<PulsePriority>,
) -> Option<Vec<AppAudioStream>> {
    Some(sample_pulse_tracks(command, None, false, priority)?.streams)
}

fn sample_pulse_tracks(
    command: &mut impl FnMut(&str, &[&str]) -> Option<String>,
    only_pids: Option<&BTreeSet<u32>>,
    confirm_inventory: bool,
    priority: Option<PulsePriority>,
) -> Option<PulseStreamSample> {
    match sample_pulse_inventory(command, only_pids, confirm_inventory, priority) {
        PulseSampleOutcome::ConfirmedEmpty => Some(PulseStreamSample {
            streams: Vec::new(),
            gains: BTreeMap::new(),
        }),
        PulseSampleOutcome::Sample(sample) => Some(sample),
        PulseSampleOutcome::Unknown => None,
    }
}

fn sample_pulse_inventory(
    command: &mut impl FnMut(&str, &[&str]) -> Option<String>,
    only_pids: Option<&BTreeSet<u32>>,
    confirm_inventory: bool,
    priority: Option<PulsePriority>,
) -> PulseSampleOutcome {
    let before = command("pactl", &["info"]).as_deref().and_then(server_cookie);
    let Some(raw) = command("pactl", &["list", "sink-inputs"]) else {
        return PulseSampleOutcome::Unknown;
    };
    let mut sample = parse_pulse_stream_sample(&raw);
    if !pulse_sink_inputs_structure_valid(&raw, &sample) {
        return PulseSampleOutcome::Unknown;
    }
    let Some(cookie) = before else {
        return if sample.streams.is_empty() {
            PulseSampleOutcome::Unknown
        } else {
            PulseSampleOutcome::Sample(sample)
        };
    };
    if sample.streams.is_empty() && !confirm_inventory {
        return if command("pactl", &["info"]).as_deref().and_then(server_cookie) == Some(cookie) {
            PulseSampleOutcome::ConfirmedEmpty
        } else {
            PulseSampleOutcome::Unknown
        };
    }
    let sinks = command("pactl", &["list", "sinks"]).as_deref().map(sink_serials).unwrap_or_default();
    let mut starts = BTreeMap::new();
    // Reserve the same bounded sixteen probes, failures included. A
    // structural multi-process or visible mixer candidate only gets read
    // scheduling priority; every resulting birth still needs independent proof.
    if let Some(pids) = priority.as_ref().and_then(|p| p.ordered_candidates(&sample.streams, cookie, &sinks)) {
        for pid in pids {
            if starts.len() >= MAX_MULTI_PROCESSES {
                break;
            }
            if only_pids.is_some_and(|selected| !selected.contains(&pid)) {
                continue;
            }
            starts.entry(pid).or_insert_with(|| probe_process_start(command, pid));
        }
    }
    for receipt in sample.streams.iter_mut().filter_map(|s| s.pulse_receipt.as_mut()) {
        let Some(pid) = receipt.process_pid else { continue };
        let Some(&sink_serial) = sinks.get(&receipt.sink) else { continue };
        if only_pids.is_some_and(|selected|!selected.contains(&pid))
            || (starts.len()>=MAX_MULTI_PROCESSES&&!starts.contains_key(&pid)) {
            continue;
        }
        let start = *starts.entry(pid).or_insert_with(|| probe_process_start(command, pid));
        if let Some(process_start) = start {
            receipt.track_owner = Some(PulseTrackOwner {
                daemon_cookie: cookie, process_start, sink_serial,
            });
        }
    }
    if confirm_inventory || sample.streams.iter().any(|row|row.pulse_receipt.is_some_and(|r|r.track_owner.is_some())) {
        // Route and process probes can outlive the initial list. Even a passive
        // publication with positive identity proof must confirm the native rows
        // before claiming their current levels. A replacement/reroute receives
        // only the second list's observation, never the prior owner proof.
        // No extra command for empty/unproven passive inventory; keep the
        // existing 16-distinct-PID budget, final sink/server and worker guards.
        let Some(latest_raw) = command("pactl", &["list", "sink-inputs"]) else {
            return PulseSampleOutcome::Unknown;
        };
        let mut latest = parse_pulse_stream_sample(&latest_raw);
        if !pulse_sink_inputs_structure_valid(&latest_raw, &latest) {
            return PulseSampleOutcome::Unknown;
        }
        retain_unchanged_track_owners(&sample.streams, &mut latest.streams);
        sample = latest;
    }
    // A numeric sink can be recycled while we inspect the input/process.
    // Do not carry the first sink's serial across the second inventory or
    // passive process probe unless the resulting route is still the same.
    if sample.streams.iter().any(|row|row.pulse_receipt.is_some_and(|r|r.track_owner.is_some())) {
        let final_sinks=command("pactl", &["list","sinks"]).as_deref().map(sink_serials).unwrap_or_default();
        for receipt in sample.streams.iter_mut().filter_map(|s|s.pulse_receipt.as_mut()) {
            if receipt.track_owner.is_some_and(|owner|final_sinks.get(&receipt.sink)!=Some(&owner.sink_serial)) {
                receipt.track_owner=None;
            }
        }
    }
    let cookie_ok = command("pactl", &["info"]).as_deref().and_then(server_cookie) == Some(cookie);
    if !cookie_ok {
        if sample.streams.is_empty() {
            return PulseSampleOutcome::Unknown;
        }
        for receipt in sample.streams.iter_mut().filter_map(|s| s.pulse_receipt.as_mut()) {
            receipt.track_owner = None;
        }
    }
    // A stale Pulse row can outlive its process, including while the final
    // route and daemon probes are in flight. Recheck the selected birth *after*
    // those probes, not before them. Keep the same two inventories and
    // one final birth observation per selected, bounded distinct process;
    // this still cannot make Pulse CLI list/write atomic.
    if confirm_inventory && let Some(pids)=only_pids {
        for &pid in pids {
            if let Some(&Some(earlier_birth))=starts.get(&pid)
                && sample.streams.iter().any(|row|row.pulse_receipt.is_some_and(|r|
                    r.process_pid==Some(pid)&&r.track_owner.is_some()))
                && probe_process_start(command,pid)!=Some(earlier_birth){
                for receipt in sample.streams.iter_mut().filter_map(|s|s.pulse_receipt.as_mut()){
                    if receipt.process_pid==Some(pid){receipt.track_owner=None;}
                }
            }
        }
    }
    if sample.streams.is_empty() {
        PulseSampleOutcome::ConfirmedEmpty
    } else {
        PulseSampleOutcome::Sample(sample)
    }
}

/// Attach the probes only to the same unambiguous row in both inventories.
fn retain_unchanged_track_owners(earlier: &[AppAudioStream], latest: &mut [AppAudioStream]) {
    let mut by_id: BTreeMap<u32, Option<&AppAudioStream>> = BTreeMap::new();
    for row in earlier {
        if let Some(id) = numeric_id(&row.stream_id) {
            by_id.entry(id).and_modify(|prior| *prior = None).or_insert(Some(row));
        }
    }
    for row in latest {
        let owner = (|| {
            let prior = by_id.get(&numeric_id(&row.stream_id)?)?.as_ref()?;
            let prior_receipt = prior.pulse_receipt?;
            let observed = row.pulse_receipt?;
            let identity = PulseStreamReceipt { track_owner: None, ..prior_receipt };
            if prior.stream_id != row.stream_id
                || prior.app_id != row.app_id
                || prior.app_name != row.app_name
                || prior.binary_name != row.binary_name
                || prior.app_identity != row.app_identity
                || !identity.same_track(observed)
            {
                return None;
            }
            prior_receipt.track_owner
        })();
        if let Some(receipt) = row.pulse_receipt.as_mut() {
            receipt.track_owner = owner;
        }
    }
}

/// The same runner is used by the worker and fake command sink. Pulse CLI
/// cannot make list and write atomic; never substitute a default or wpctl ID.
pub(in crate::bigpicture) fn execute_pulse(
    intent: &Intent,
    ceiling: u8,
    fresh: impl Fn() -> bool,
    mut command: impl FnMut(&str, &[&str]) -> Option<String>,
) -> bool {
    let live = || fresh() && intent.active();
    if let Some(evidence) = &intent.write_evidence
        && evidence.started.swap(true, Ordering::AcqRel)
    {
        return false;
    }
    fn sample(
        intent: &Intent,
        command: &mut impl FnMut(&str, &[&str]) -> Option<String>,
    ) -> Option<PulseStreamSample> {
        if cfg!(test) && intent.owner().is_none() {
            return command("pactl", &["list", "sink-inputs"])
                .as_deref().map(parse_pulse_stream_sample);
        }
        if let Some(cohort)=intent.binding.multi_cohort.as_ref(){
            let selected:BTreeSet<_>=cohort.launches.iter().map(|launch|launch.process.0).collect();
            if selected.len()>MAX_MULTI_PROCESSES{return None;}
            sample_pulse_tracks(command,Some(&selected),true,None)
        }else{
            let selected=intent.binding.receipt.process_pid.map(|pid|BTreeSet::from([pid]));
            sample_pulse_tracks(command,selected.as_ref(),true,None)
        }
    }
    fn publication(owner: Option<AudioScope>, streams: &[AppAudioStream]) -> Publication<'_> {
        Publication { backend: StreamBackend::ObservedPulseSinkInput, owner, streams }
    }
    if !live() {
        return false;
    }
    let Some(snapshot) = sample(intent, &mut command) else { return false };
    let latest = publication(intent.owner(), &snapshot.streams);
    // Do not reuse the paint-time witness on the worker. Revalidate the
    // active native launch independently, including before the actual write.
    let Some((id, change)) = intent.authorize_with(
        latest, intent.binding.current_launch_verified(),
    ) else { return false };
    let Some(before) = intent.binding.verified_stream(latest) else { return false };
    let prior_gains = snapshot.gains.get(id);
    let prior_mute = before.observed_pulse_mute();
    let (cmd, expected_gains) = match change {
        TrackChange::Volume(pct) => {
            let Some((cmd, gains)) = prior_gains.and_then(|g| g.command(id, pct, ceiling)) else {
                return false;
            };
            (cmd, Some(gains))
        }
        TrackChange::Mute { set, .. } => {
            let Ok(cmd) = set_stream_mute(id, set) else { return false };
            (cmd, None)
        }
    };
    let args: Vec<_> = cmd.args.iter().map(String::as_str).collect();
    if !live() || !intent.binding.current_launch_verified() || !live()
        || command(&cmd.program, &args).is_none() || !live()
    {
        return false;
    }
    let Some(observed) = sample(intent, &mut command) else { return false };
    let Some(after) = intent.binding.verified_stream(publication(intent.owner(), &observed.streams)) else {
        return false;
    };
    let after_gains = observed.gains.get(id);
    let verified = live() && intent.binding.current_launch_verified() && live() && match change {
        TrackChange::Volume(_) => after_gains == expected_gains.as_ref()
            && after.observed_pulse_mute() == prior_mute,
        TrackChange::Mute { set, .. } => after.observed_pulse_mute() == Some(set)
            && after_gains == prior_gains,
    };
    if !verified {
        return false;
    }
    if let Some(evidence) = &intent.write_evidence {
        let expected = match change {
            TrackChange::Volume(_) => expected_gains,
            TrackChange::Mute { .. } => prior_gains.cloned(),
        };
        // The parser's projection of the *independently verified* vector is
        // the real settled slider value, including asymmetric peak limiting.
        // No recomputation from a UI percentage or unrelated publication.
        return evidence.proof.set(TrackWriteProof {
            id: id.to_owned(),
            track: intent.binding.receipt,
            app_identity: intent.binding.app_identity.clone(),
            change,
            expected,
            readback: after_gains.cloned(),
            before_mute: prior_mute,
            levels: (after.observed_pulse_volume(), after.observed_pulse_mute()),
        }).is_ok();
    }
    true
}

type AppProcess = (AppId, u32, u64);
type TrackNode = (u32, u64); // Pulse-server incarnation, PipeWire node serial.
type ProcessBirth = (u32, u64); // Process ID and kernel start ticks.

/// Identity proposed by the Pulse track, never authority by itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SteamLaunch {
    scope: AudioScope,
    app: AppId,
    process: ProcessBirth,
}

impl SteamLaunch {
    fn for_track(scope: AudioScope, app: AppId, receipt: PulseStreamReceipt) -> Option<Self> {
        if scope.account == 0 || scope.login == 0 || scope.playing_revision == 0
            || app == 0 || scope.playing != Some(app) || receipt.game != Some(app)
        {
            return None;
        }
        Some(Self { scope, app, process: receipt.secure_process()? })
    }

    fn verified(self) -> bool {
        #[cfg(test)]
        {
            SYNTHETIC_LAUNCH.with(|launch| launch.get() == Some(self))
                || SYNTHETIC_MULTI_LAUNCHES.with(|launches|launches.borrow().contains(&self))
        }
        #[cfg(not(test))]
        {
            // Process identity is independent of graphics policy availability.
            // The existing verifier checks the same stable active launch ticket
            // and kernel-attested process birth/lineage.
            let (pid, birth) = self.process;
            client::verify_managed_launch_process(
                self.scope.account, self.scope.login, self.app, self.scope.playing_revision,
                pid, birth,
            )
        }
    }
}

#[cfg(test)]
std::thread_local! {
    static SYNTHETIC_LAUNCH: std::cell::Cell<Option<SteamLaunch>> = const { std::cell::Cell::new(None) };
    static SYNTHETIC_MULTI_LAUNCHES:std::cell::RefCell<Vec<SteamLaunch>>=const{std::cell::RefCell::new(Vec::new())};
}

const STEAM_LAUNCH_DISPLAY_FRESH: Duration = Duration::from_millis(200);

/// A readback is evidence for one scope and process incarnation only.
#[derive(Clone, Copy, Debug)]
struct LaunchObservation {
    launch: SteamLaunch,
    sampled_at: Instant,
    verified: bool,
}

impl LaunchObservation {
    fn fresh(self, launch: SteamLaunch, now: Instant) -> bool {
        self.launch == launch && now.checked_duration_since(self.sampled_at)
            .is_some_and(|age| age < STEAM_LAUNCH_DISPLAY_FRESH)
    }

    fn permits(self, launch: SteamLaunch, now: Instant) -> bool {
        self.verified && self.fresh(launch, now)
    }
}

/// One bounded read-only process verifier per visible dedicated gate.
/// The frontend never waits; the worker exits when the gate is dropped.
#[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
struct LaunchProbeWorker {
    requests: std::sync::mpsc::SyncSender<(u64, SteamLaunch, egui::Context)>,
    results: std::sync::mpsc::Receiver<(u64, LaunchObservation)>,
    pending: bool,
}

#[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
impl LaunchProbeWorker {
    fn spawn() -> Option<Self> {
        let (requests, inbox) = std::sync::mpsc::sync_channel::<(u64, SteamLaunch, egui::Context)>(1);
        let (outbox, results) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().name("qam-launch-readback".into()).spawn(move || {
            while let Ok((generation, launch, ctx)) = inbox.recv() {
                // The age includes the verification itself: a stalled probe
                // must not be accepted merely because it has just returned.
                let sampled_at = Instant::now();
                let verified = launch.verified();
                if outbox.send((generation, LaunchObservation { launch, sampled_at, verified })).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        }).ok()?;
        Some(Self { requests, results, pending: false })
    }
}

#[derive(Default)]
struct SteamLaunchReadback {
    current: Option<SteamLaunch>,
    generation: u64,
    observed: Option<LaunchObservation>,
    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    worker: Option<LaunchProbeWorker>,
    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    worker_failed: bool,
}

impl SteamLaunchReadback {
    fn select(&mut self, launch: Option<SteamLaunch>) {
        if self.current != launch {
            self.generation = self.generation.saturating_add(1);
            self.current = launch;
            self.observed = None;
            // A disconnected or unavailable verifier is not a permanent
            // product disable. An explicit new scope can start a fresh
            // worker, but a failed worker is never respawned every paint.
            #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
            { self.worker_failed = false; }
        }
    }

    fn clear(&mut self) {
        self.select(None);
    }

    fn accept(&mut self, generation: u64, observation: LaunchObservation, now: Instant) {
        if self.generation != u64::MAX && generation == self.generation
            && self.current.is_some_and(|launch| observation.fresh(launch, now))
        {
            self.observed = Some(observation);
        }
    }

    fn read(&self, launch: SteamLaunch, now: Instant) -> Option<LaunchObservation> {
        (self.generation != u64::MAX && self.current == Some(launch))
            .then_some(self.observed).flatten().filter(|proof| proof.permits(launch, now))
    }

    fn observe(&mut self, launch: SteamLaunch, now: Instant, ctx: &egui::Context) {
        self.select(Some(launch));
        if self.generation == u64::MAX {
            return;
        }
        #[cfg(test)]
        {
            // No proc access in unit tests: the existing thread-local witness
            // produces the same observation synchronously and deterministically.
            let _ = ctx;
            if !self.observed.is_some_and(|proof| proof.fresh(launch, now)) {
                self.accept(self.generation, LaunchObservation {
                    launch, sampled_at: now, verified: launch.verified(),
                }, now);
            }
        }
        #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
        {
            if self.worker.is_none() && !self.worker_failed {
                self.worker = LaunchProbeWorker::spawn();
                self.worker_failed = self.worker.is_none();
            }
            let mut result = None;
            if let Some(worker) = self.worker.as_mut() {
                match worker.results.try_recv() {
                    Ok(received) => {
                        worker.pending = false;
                        result = Some(received);
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.worker_failed = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            if self.worker_failed { self.worker = None; }
            if let Some((generation, observation)) = result {
                self.accept(generation, observation, now);
            }
            // Refresh shortly before the TTL rather than blocking painting or
            // dropping focus every time the regular proof expires.
            const REFRESH: Duration = Duration::from_millis(150);
            let refresh_due = !self.observed.is_some_and(|proof| proof.launch == launch
                && now.checked_duration_since(proof.sampled_at).is_some_and(|age| age < REFRESH));
            if let Some(worker) = self.worker.as_mut() {
                if refresh_due && !worker.pending {
                    match worker.requests.try_send((self.generation, launch, ctx.clone())) {
                        Ok(()) => worker.pending = true,
                        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => self.worker_failed = true,
                        Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                    }
                }
            }
            if self.worker_failed { self.worker = None; }
            if let Some(proof) = self.observed.filter(|proof| proof.fresh(launch, now)) {
                let wake = if refresh_due { STEAM_LAUNCH_DISPLAY_FRESH } else { REFRESH };
                ctx.request_repaint_after((proof.sampled_at + wake).saturating_duration_since(now));
            }
        }
        #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
        let _ = (now, ctx);
    }

    fn bind(&mut self, binding: &mut Binding, now: Instant, ctx: &egui::Context) -> bool {
        let Some(launch) = binding.steam_launch() else {
            self.clear();
            return cfg!(test) && binding.owner.is_none();
        };
        self.observe(launch, now, ctx);
        binding.launch_observation = self.read(launch, now);
        binding.launch_observation.is_some()
    }

    #[cfg(test)]
    fn permits(&mut self, binding: &Binding, now: Instant) -> bool {
        self.bind(&mut binding.clone(), now, &egui::Context::default())
    }
}

/// One bounded asynchronous batch for the complete distinct process set,
/// not a per-track worker or a synchronous proc walk on the UI thread.
#[derive(Clone,Debug)]
struct MultiLaunchObservation{
    cohort:Arc<MultiCohort>,
    sampled_at:Instant,
    verified:bool,
}
impl MultiLaunchObservation{
    fn fresh(&self,cohort:&Arc<MultiCohort>,now:Instant)->bool{
        self.cohort==*cohort && now.checked_duration_since(self.sampled_at)
            .is_some_and(|age|age<STEAM_LAUNCH_DISPLAY_FRESH)
    }
    fn permits(&self,cohort:&Arc<MultiCohort>,now:Instant)->bool{self.verified&&self.fresh(cohort,now)}
}

#[cfg(all(not(test),target_os="linux",target_arch="aarch64"))]
struct MultiLaunchWorker {
    requests:std::sync::mpsc::SyncSender<(u64,Arc<MultiCohort>,egui::Context)>,
    results:std::sync::mpsc::Receiver<(u64,MultiLaunchObservation)>,
    pending:bool,
}
#[cfg(all(not(test),target_os="linux",target_arch="aarch64"))]
impl MultiLaunchWorker{
    fn spawn()->Option<Self>{
        let (requests,inbox)=std::sync::mpsc::sync_channel::<(u64,Arc<MultiCohort>,egui::Context)>(1);
        let (outbox,results)=std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().name("qam-cohort-readback".into()).spawn(move||{
            while let Ok((generation,cohort,ctx))=inbox.recv(){
                let sampled_at=Instant::now();
                let verified=cohort.verified();
                if outbox.send((generation,MultiLaunchObservation{cohort,sampled_at,verified})).is_err(){break;}
                ctx.request_repaint();
            }
        }).ok()?;
        Some(Self{requests,results,pending:false})
    }
}

#[derive(Default)]
struct MultiLaunchReadback{
    current:Option<Arc<MultiCohort>>,
    generation:u64,
    observed:Option<MultiLaunchObservation>,
    #[cfg(all(not(test),target_os="linux",target_arch="aarch64"))]
    worker:Option<MultiLaunchWorker>,
    #[cfg(all(not(test),target_os="linux",target_arch="aarch64"))]
    worker_failed:bool,
}
impl MultiLaunchReadback{
    fn select(&mut self,cohort:Option<Arc<MultiCohort>>){
        if self.current!=cohort{
            self.generation=self.generation.saturating_add(1);
            self.current=cohort;
            self.observed=None;
            #[cfg(all(not(test),target_os="linux",target_arch="aarch64"))]
            {self.worker_failed=false;}
        }
    }
    fn clear(&mut self){self.select(None);}
    fn accept(&mut self,generation:u64,observation:MultiLaunchObservation,now:Instant){
        if self.generation!=u64::MAX && generation==self.generation
            && self.current.as_ref().is_some_and(|cohort|observation.fresh(cohort,now)){
            self.observed=Some(observation);
        }
    }
    fn read(&self,cohort:&Arc<MultiCohort>,now:Instant)->Option<MultiLaunchObservation>{
        (self.generation!=u64::MAX&&self.current.as_ref()==Some(cohort)).then_some(self.observed.as_ref())
            .flatten().filter(|proof|proof.permits(cohort,now)).cloned()
    }
    fn observe(&mut self,cohort:Arc<MultiCohort>,now:Instant,ctx:&egui::Context){
        self.select(Some(cohort.clone()));
        if self.generation==u64::MAX{return;}
        #[cfg(test)]
        {
            let _=ctx;
            if !self.observed.as_ref().is_some_and(|proof|proof.fresh(&cohort,now)){
                let verified=cohort.verified();
                self.accept(self.generation,MultiLaunchObservation{cohort,sampled_at:now,verified},now);
            }
        }
        #[cfg(all(not(test),target_os="linux",target_arch="aarch64"))]
        {
            if self.worker.is_none()&&!self.worker_failed{
                self.worker=MultiLaunchWorker::spawn();
                self.worker_failed=self.worker.is_none();
            }
            let mut result=None;
            if let Some(worker)=self.worker.as_mut(){
                match worker.results.try_recv(){
                    Ok(received)=>{worker.pending=false;result=Some(received);}
                    Err(std::sync::mpsc::TryRecvError::Disconnected)=>self.worker_failed=true,
                    Err(std::sync::mpsc::TryRecvError::Empty)=>{}
                }
            }
            if self.worker_failed{self.worker=None;}
            if let Some((generation,observation))=result{self.accept(generation,observation,now);}
            const REFRESH:Duration=Duration::from_millis(150);
            let refresh_due=!self.observed.as_ref().is_some_and(|proof|proof.cohort==cohort
                && now.checked_duration_since(proof.sampled_at).is_some_and(|age|age<REFRESH));
            if let Some(worker)=self.worker.as_mut(){
                if refresh_due&&!worker.pending{
                    match worker.requests.try_send((self.generation,cohort.clone(),ctx.clone())){
                        Ok(())=>worker.pending=true,
                        Err(std::sync::mpsc::TrySendError::Disconnected(_))=>self.worker_failed=true,
                        Err(std::sync::mpsc::TrySendError::Full(_))=>{}
                    }
                }
            }
            if self.worker_failed{self.worker=None;}
            if let Some(proof)=self.observed.as_ref().filter(|proof|proof.fresh(&cohort,now)){
                let wake=if refresh_due{STEAM_LAUNCH_DISPLAY_FRESH}else{REFRESH};
                ctx.request_repaint_after((proof.sampled_at+wake).saturating_duration_since(now));
            }
        }
        #[cfg(not(any(test,all(target_os="linux",target_arch="aarch64"))))]
        let _=(now,ctx);
    }
}

/// A stale Pulse node does not acquire the identity of a newly recycled PID.
/// Keep this observation across row retirement and background/foreground changes.
#[derive(Default)]
struct TrackBirths(BTreeMap<TrackNode, Option<ProcessBirth>>);

impl TrackBirths {
    fn identity(receipt: PulseStreamReceipt) -> Option<(TrackNode, ProcessBirth)> {
        let owner = receipt.track_owner?;
        Some(((owner.daemon_cookie, receipt.serial), (receipt.process_pid?, owner.process_start)))
    }

    fn observe(&mut self, latest: Publication<'_>) {
        if latest.backend != StreamBackend::ObservedPulseSinkInput {
            return;
        }
        for (node, birth) in latest.streams.iter()
            .filter_map(|stream| stream.pulse_receipt.and_then(Self::identity))
        {
            if let Some(prior) = self.0.get_mut(&node) {
                if *prior != Some(birth) {
                    *prior = None;
                }
            } else if self.0.len() < 4096 {
                self.0.insert(node, Some(birth));
            }
        }
    }

    fn permits(&self, binding: &Binding) -> bool {
        match Self::identity(binding.receipt) {
            Some((node, birth)) => self.0.get(&node) == Some(&Some(birth)),
            None => cfg!(test) && binding.owner.is_none(),
        }
    }
}

/// A live app identity may survive an exit event briefly in the Pulse graph.
/// Never grant a new app-shortcut visit to a known process from an older launch.
#[derive(Default)]
struct GameProcesses {
    scope: Option<AudioScope>,
    live: BTreeSet<AppProcess>,
    retired: VecDeque<AppProcess>,
}

impl GameProcesses {
    fn key(r:PulseStreamReceipt)->Option<AppProcess> {
        let (pid,birth)=r.secure_process()?;
        Some((r.game?,pid,birth))
    }

    // Empty, ambiguous and unavailable frames must still retire previously
    // verified processes. Raw Pulse candidates do not belong to the old
    // launch and must not poison the next launch's retirement history.
    fn observe(&mut self, latest: Publication<'_>) {
        let Some(scope) = latest.owner else { return };
        if self.scope != Some(scope) {
            for process in std::mem::take(&mut self.live) {
                if !self.retired.contains(&process) {
                    self.retired.push_back(process);
                }
            }
            self.scope = Some(scope);
        }
    }

    // Call only after confirming the launch independently of Pulse.
    fn permits(&mut self, binding: &Binding, latest: Publication<'_>) -> bool {
        self.observe(latest);
        if self.retired.len() > 1024 {
            return false;
        }
        let Some(process) = Self::key(binding.receipt) else {
            return cfg!(test) && latest.owner.is_none();
        };
        if self.retired.contains(&process) {
            return false;
        }
        self.live.insert(process);
        true
    }
}

// The real host refreshes mixer state every four seconds. Hold the *logical
// focus only* for at most two of those periods when the selected observed
// track temporarily disappears. No gain, mute, touch, or worker lease lives
// here. A new/unknown track cannot inherit it, and explicit navigation wins.
const MISSING_TRACK_FOCUS_MAX:Duration=Duration::from_secs(8);

struct MissingTrackFocus {
    id:Id,
    track:PulseTrackFocus,
    app_identity: PulseAppIdentity,
    receipt:PulseStreamReceipt,
    numeric_id:u32,
    owner:AudioScope,
    kind:BindingKind,
    deadline:Instant,
}

impl MissingTrackFocus {
    fn replaced_in_process(&self, latest: Publication<'_>) -> bool {
        if latest.owner != Some(self.owner) || latest.backend != StreamBackend::ObservedPulseSinkInput
            || latest.streams.iter().any(|stream| numeric_id(&stream.stream_id) == Some(self.numeric_id))
        {
            return false;
        }
        let Some(old_birth) = self.receipt.secure_process() else { return false };
        let Some(old_owner) = self.receipt.track_owner else { return false };
        latest.streams.iter().any(|stream| {
            let Some(receipt) = stream.pulse_receipt else { return false };
            let Some(id) = numeric_id(&stream.stream_id) else { return false };
            id != self.numeric_id && stream.stream_id == id.to_string()
                && stream.app_identity == self.app_identity
                && receipt.game == self.receipt.game
                && stream.app_id == self.receipt.game
                && stream.secure_pid == self.receipt.secure_pid
                && receipt.secure_process() == Some(old_birth)
                && receipt.track_owner.is_some_and(|owner| owner.daemon_cookie == old_owner.daemon_cookie)
                && receipt.serial != self.receipt.serial
                && receipt.focus_identity().is_some()
                && has_label(stream) && !transient_source(stream)
                && latest.streams.iter().filter(|s| numeric_id(&s.stream_id) == Some(id)).count() == 1
                && latest.streams.iter().filter(|s| s.pulse_receipt.is_some_and(|r| r.serial == receipt.serial)).count() == 1
        })
    }

    fn conflicts_with(&self, stream: &AppAudioStream) -> bool {
        if numeric_id(&stream.stream_id) != Some(self.numeric_id) {
            return false;
        }
        fn differs<T: PartialEq>(old: Option<T>, new: Option<T>) -> bool {
            matches!((old, new), (Some(old), Some(new)) if old != new)
        }
        // A torn sample cannot prove the old track, but known incompatible
        // fields can disprove its logical anchor before full proof returns.
        // Missing evidence itself is still a temporary unavailable sample.
        let old = self.receipt;
        if self.app_identity != stream.app_identity || differs(old.game, stream.app_id)
            || differs(old.process_pid, stream.secure_pid.filter(|pid| *pid > 1))
        {
            return true;
        }
        let Some(new) = stream.pulse_receipt else { return false; };
        new.serial != self.track.serial
            || new.focus_identity().is_some_and(|key| key != self.track)
            || differs(old.process_pid, new.process_pid)
            || differs(old.process_pid, new.secure_pid.filter(|pid| *pid > 1))
            || differs(old.game, new.game)
            || old.track_owner.zip(new.track_owner).is_some_and(|(old, new)| {
                (new.daemon_cookie != 0 && old.daemon_cookie != new.daemon_cookie)
                    || (new.process_start != 0 && old.process_start != new.process_start)
            })
    }
}

#[derive(Default)]
struct TrackFocusHold(Option<MissingTrackFocus>);
impl TrackFocusHold {
    fn prepare(&mut self,current:Option<Id>,now:Instant){
        if self.0.as_ref().is_some_and(|old|current!=Some(old.id) || now>=old.deadline || !old.kind.is_live()){
            self.0=None;
        }
    }
    fn remember(&mut self,binding:&Binding,current:Option<Id>,now:Instant){
        let (Some(owner),Some(track),Some(id))=(binding.owner,binding.receipt.focus_identity(),current)else{return;};
        if owner.account==0 || owner.login==0 || !binding.kind.is_live(){return;}
        let row=binding.row_id();
        if id!=row && (!matches!(&binding.kind,BindingKind::Mixer)
            || id!=qa_id(&format!("{}:mute",binding.row_key()))){return;}
        let Some(deadline)=now.checked_add(MISSING_TRACK_FOCUS_MAX)else{return;};
        self.0=Some(MissingTrackFocus{id,track,app_identity:binding.app_identity.clone(),receipt:binding.receipt,numeric_id:binding.numeric_id,owner,kind:binding.kind.clone(),deadline});
    }
    fn remember_gate(&mut self,gate:&Gate,current:Option<Id>,now:Instant){
        let Some(b)=gate.displayed.as_ref()else{return;};
        // An independently observed gain must not renew an absent mute
        // placeholder forever (or vice versa). Require the actual control.
        let visible=(current==Some(b.row_id()) && gate.gain_rect.is_some())
            || (current==Some(qa_id(&format!("{}:mute",b.row_key()))) && gate.mute_rect.is_some());
        if visible{self.remember(b,current,now);}
    }
    fn retire_replaced(&mut self, latest: Publication<'_>) -> bool {
        if self.0.as_ref().is_some_and(|hold| hold.replaced_in_process(latest)) {
            self.0 = None;
            return true;
        }
        false
    }
    fn valid_missing(&mut self,current:Option<Id>,latest:Option<Publication<'_>>,now:Instant)->Option<Id>{
        self.prepare(current,now);
        if latest.is_some_and(|p| self.retire_replaced(p)) { return None; }
        let hold=self.0.as_ref()?;
        if latest.is_some_and(|p|p.owner!=Some(hold.owner) || (p.backend==StreamBackend::ObservedPulseSinkInput
            && p.streams.iter().any(|s|hold.conflicts_with(s)))){
            self.0=None;
            return None;
        }
        Some(hold.id)
    }
    fn prepare_mixer_focus(
        &mut self, current: Option<Id>, latest: Option<Publication<'_>>, now: Instant,
    ) -> bool {
        let selected = self.0.as_ref().is_some_and(|old| current == Some(old.id));
        // valid_missing also handles a known replacement, same-numeric-ID
        // conflict and expiry. A user move to another row clears the old
        // anchor without fencing the new row's independent gesture.
        if selected {
            self.valid_missing(current, latest, now).is_none()
        } else {
            self.prepare(current, now);
            false
        }
    }

    fn show_missing(&mut self,rows:&mut DrawerRows<'_>,latest:Option<Publication<'_>>,
        now:Instant,reason:&str)->bool{
        if !rows.active || !rows.ui.is_enabled() || rows.ui.ctx().will_discard(){self.0=None;return false;}
        let Some(id)=self.valid_missing(rows.focus.current,latest,now)else{return false;};
        if rows.focus.exists(id){return false;}
        // The note is the real current geometry. Empty hit clip registers a
        // focus-only unavailable item (like the prior offscreen reveal path).
        // Discard its Hit entirely, including any old confirm used to reveal.
        // No current volume/mute, no old label, no action, no pointer Response.
        let y=rows.y;
        rows.note(reason);
        let rect=egui::Rect::from_min_max(egui::pos2(rows.span.min,y),
            egui::pos2(rows.span.max,rows.y));
        let _=rows.focus.item(rows.ui,id,rect,egui::Rect::NOTHING,rows.place);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TrackContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

fn route_changed(old: &Binding, new: &Binding) -> bool {
    old.receipt.sink != new.receipt.sink
        || old.receipt.track_owner.map(|o| o.sink_serial)
            != new.receipt.track_owner.map(|o| o.sink_serial)
}

#[derive(Default)]
pub(super) struct Gate {
    displayed: Option<Binding>,
    game_processes: GameProcesses,
    steam_launch_readback: SteamLaunchReadback,
    multi_launch_readback:MultiLaunchReadback,
    track_births: TrackBirths,
    pointer_owner: bool,
    gain_contact: Option<TrackContact>,
    gain_pointer_pos: Option<egui::Pos2>,
    mixer_gain_endpoint: MixerGainEndpoint,
    mute_pointer_owner: bool,
    mute_contact: Option<TrackContact>,
    gain_visible: Option<Arc<AtomicBool>>,
    mute_visible: Option<Arc<AtomicBool>>,
    gain_rect: Option<egui::Rect>,
    mute_rect: Option<egui::Rect>,
    control_observation: ControlObservation,
    surface: Option<TrackSurface>,
    last_frame: Option<u64>,
    visit: Option<Arc<AtomicBool>>,
    // A proved same-process group has one independently revocable gate per
    // exact track, never an aggregate write or an ordinal/label-based target.
    group_rows: BTreeMap<u32, Gate>,
    group_current: Option<Id>,
    group_member: bool,
    // A zero Step between repeats is not evidence the direction was released.
    // After a gap, route/sink change, disconnect, cohort/single switch, or
    // read-only handoff, only a newly admitted direction edge may rearm it.
    fresh_direction_after_gap: bool,
    fenced_group_tracks: BTreeSet<u32>,
    focus_hold: TrackFocusHold,
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.reset();
    }
}

impl Gate {
    fn has_displayed(&self) -> bool {
        self.displayed.is_some() || !self.group_rows.is_empty()
    }

    fn clear_gain_pointer(&mut self) {
        self.pointer_owner = false;
        self.gain_contact = None;
        self.gain_pointer_pos = None;
        self.mixer_gain_endpoint = MixerGainEndpoint::default();
    }

    fn clear_mute_pointer(&mut self) {
        self.mute_pointer_owner = false;
        self.mute_contact = None;
    }

    pub(super) fn reset(&mut self) {
        self.reset_single();
        self.clear_group();
        self.focus_hold=Default::default();
    }

    // A route can leave and return between paints. Keep only navigation
    // and independently validated launch evidence, never the old gesture.
    pub(super) fn retire_route_gestures(&mut self) {
        if self.has_displayed() || self.focus_hold.0.is_some() || !self.fenced_group_tracks.is_empty() {
            self.fresh_direction_after_gap = true;
        }
        self.reset_single();
        self.clear_group_rows();
    }

    /// Retire only the affected numeric track ID without disturbing unrelated
    /// live peers whose exact route and layout did not change.
    pub(super) fn retire_track_route(&mut self, numeric_id: u32) {
        if !self.group_rows.is_empty() {
            if let Some(removed) = self.group_rows.remove(&numeric_id) {
                if self.group_current == removed.current_track() {
                    self.group_current = None;
                }
                self.fenced_group_tracks.insert(numeric_id);
            }
        } else if self.displayed.as_ref().is_some_and(|b| b.numeric_id == numeric_id)
            || self.focus_hold.0.as_ref().is_some_and(|h| h.numeric_id == numeric_id)
        {
            self.fresh_direction_after_gap = true;
            self.reset_single();
        }
    }

    pub(super) fn retire_steam_launch(&mut self) {
        if self.has_displayed() || self.focus_hold.0.is_some() || !self.fenced_group_tracks.is_empty() {
            self.fresh_direction_after_gap = true;
        }
        self.steam_launch_readback.clear();
        self.reset();
    }

    fn clear_group(&mut self) {
        self.clear_group_rows();
        self.fenced_group_tracks.clear();
        self.multi_launch_readback.clear();
    }
    fn clear_group_rows(&mut self){
        self.group_rows.clear();
        self.group_current=None;
    }

    fn reset_single(&mut self) {
        if let Some(visit) = self.visit.take() {
            visit.store(false, Ordering::Release);
        }
        self.displayed = None;
        self.clear_gain_pointer();
        self.clear_mute_pointer();
        revoke(&mut self.gain_visible);
        revoke(&mut self.mute_visible);
        self.gain_rect = None;
        self.mute_rect = None;
        self.control_observation = ControlObservation::default();
        self.surface = None;
    }

    /// A receipt belongs to the exact observed row and the uninterrupted
    /// lease for its particular control, not the reusable slider/stream ID.
    pub(super) fn owns_receipt(&self, intent: &Intent) -> bool {
        if self.group_rows.is_empty() {
            return self.owns_local_receipt(intent);
        }
        // The numeric ID only locates the candidate. The child still checks
        // the exact binding and the original view/control leases.
        self.group_rows.get(&intent.binding.numeric_id)
            .is_some_and(|gate| gate.owns_local_receipt(intent))
    }

    fn owns_local_receipt(&self, intent: &Intent) -> bool {
        let visible = match intent.change {
            TrackChange::Volume(_) => self.gain_visible.as_ref(),
            TrackChange::Mute { .. } => self.mute_visible.as_ref(),
        };
        intent.active()
            && self.displayed.as_ref() == Some(&intent.binding)
            && self.visit.as_ref().is_some_and(|lease| Arc::ptr_eq(lease, &intent.visit))
            && visible.zip(intent.visible_lease.as_ref())
                .is_some_and(|(live, sent)| Arc::ptr_eq(live, sent))
    }

    /// A refused, stale, or timed-out write requires a new explicit gesture.
    /// Keep the current row's readback and error available for recovery.
    pub(super) fn cancel_receipt_gesture(&mut self, intent: &Intent) {
        let gate = if self.group_rows.is_empty() {
            Some(self)
        } else {
            self.group_rows.get_mut(&intent.binding.numeric_id)
        };
        if let Some(gate) = gate && gate.owns_local_receipt(intent) {
            gate.clear_gain_pointer();
            gate.clear_mute_pointer();
            // An old held direction is not an explicit retry. Leave the
            // exact readback/receipt alive, but require a new direction edge
            // after the current track's failed gain write.
            if matches!(intent.change, TrackChange::Volume(_)) {
                gate.fresh_direction_after_gap = true;
            }
        }
    }

    pub(super) fn current_track(&self) -> Option<Id> {
        self.group_current.or_else(|| self.displayed.as_ref().map(Binding::row_id))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cohort(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        latest: Publication<'_>,
        tracks: Vec<&AppAudioStream>,
        kind: BindingKind,
        multi_cohort:Option<Arc<MultiCohort>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        if self.displayed.is_some() {
            self.fresh_direction_after_gap = true;
        }
        self.reset_single();
        self.track_births.observe(latest);
        let bindings: Option<Vec<_>> = tracks.iter().map(|stream|
            select_bound_cohort(kind.clone(),latest,stream,multi_cohort.clone())).collect();
        let now = Instant::now();
        let ctx = rows.ui.ctx().clone();
        let Some(mut bindings) = bindings else {
            if !self.group_rows.is_empty() || !self.fenced_group_tracks.is_empty() {
                self.fresh_direction_after_gap = true;
            }
            self.steam_launch_readback.clear();
            self.clear_group();
            level(rows, step, "app-volume-unknown", super::icons::SPEAKER_HIGH,
                super::t!("Per-app volume"), None, 0, false);
            rows.note(super::t!("Unavailable"));
            return None;
        };
        let tracks_proven=bindings.iter().all(|binding|self.track_births.permits(binding));
        let verified=if let Some(cohort)=multi_cohort.as_ref(){
            self.steam_launch_readback.clear();
            if tracks_proven{
                self.multi_launch_readback.observe(cohort.clone(),now,&ctx);
                if let Some(observation)=self.multi_launch_readback.read(cohort,now){
                    for binding in &mut bindings{binding.multi_observation=Some(observation.clone());}
                    bindings.iter().all(|binding|self.game_processes.permits(binding,latest))
                }else{false}
            }else{self.multi_launch_readback.clear();false}
        }else{
            self.multi_launch_readback.clear();
            if !tracks_proven {self.steam_launch_readback.clear();}
            tracks_proven&&bindings.iter_mut().all(|binding|
                !matches!(&kind,BindingKind::Steam(_))||
                (self.steam_launch_readback.bind(binding,now,&ctx)&&self.game_processes.permits(binding,latest)))
        };
        if !verified{
            // Drop all writable rows immediately. Keep the single bounded
            // pending multi-launch probe only for this exact current cohort.
            if !self.group_rows.is_empty() || !self.fenced_group_tracks.is_empty() {
                self.fresh_direction_after_gap = true;
            }
            self.clear_group_rows();
            level(rows,step,"app-volume-unknown",super::icons::SPEAKER_HIGH,
                super::t!("Per-app volume"),None,0,false);
            rows.note(super::t!("Unavailable"));
            return None;
        }
        let active_ids: BTreeSet<_> = bindings.iter().map(|binding| binding.numeric_id).collect();
        for (&id, gate) in &self.group_rows {
            if !active_ids.contains(&id) && gate.fresh_direction_after_gap {
                self.fenced_group_tracks.insert(id);
            }
        }
        self.group_rows.retain(|id, _| active_ids.contains(id));
        let mut intent = None;
        let fresh_direction = fresh_gain_direction(&ctx, step);
        let allow_direction = !self.fresh_direction_after_gap || fresh_direction;
        let total = bindings.len();
        for (index, (stream, binding)) in tracks.into_iter().zip(bindings).enumerate() {
            let name = numbered_track_label(
                Some(super::t!("Per-app volume")), &stream.app_name, index + 1, total,
            );
            let gate = self.group_rows.entry(binding.numeric_id).or_default();
            gate.group_member = true;
            if self.fenced_group_tracks.remove(&binding.numeric_id) {
                gate.fresh_direction_after_gap = true;
            }
            let next = gate.draw_stream(rows, step, stream, latest.backend, &name, Some(binding),
                usable, "app-volume-readonly:cohort", pending || intent.is_some(), false,
                allow_direction);
            if intent.is_none() {
                intent = next;
            }
        }
        // Preserve the previous receipt only while that exact row still has
        // a live visible visit. Controller focus retains the exact same row
        // ID even if inventory order or another member changes.
        self.group_current = intent.as_ref().map(Intent::track_id).or_else(||
            self.group_current.filter(|id| self.group_rows.values()
                .any(|gate| gate.current_track() == Some(*id))));
        if intent.as_ref().is_some_and(|i| matches!(i.change, TrackChange::Volume(_))) && fresh_direction {
            self.fresh_direction_after_gap = false;
        }
        intent
    }

    fn observe_cohort_gain_gap(&mut self, game: AppId, latest: Publication<'_>) {
        if latest.backend != StreamBackend::ObservedPulseSinkInput
            || latest.owner.is_none_or(|owner| owner.playing != Some(game))
        {
            return;
        }
        let mut tracks = latest.streams.iter().filter(|track| game_candidate(track, game));
        if let (Some(first), Some(second)) = (tracks.next(), tracks.next())
            && std::iter::once(first).chain(std::iter::once(second)).chain(tracks)
                .any(|track| track.observed_pulse_volume().is_none())
        {
            self.fresh_direction_after_gap = true;
            self.clear_group_rows();
            self.reset_single();
        }
    }

    fn draw_partial_readback(
        &mut self, rows: &mut DrawerRows<'_>, game: AppId,
        latest: Publication<'_>, tracks: Vec<&AppAudioStream>,
    ) {
        // Pending writes and held gestures from every member retire
        // immediately, including the track that still has a known gain.
        self.fresh_direction_after_gap = true;
        self.reset_single();
        self.clear_group();
        let now = Instant::now();
        let ctx = rows.ui.ctx().clone();
        let bindings = tracks.iter().map(|track|
            binding_for_row(BindingKind::Steam(game), latest, track, None))
            .collect::<Option<Vec<_>>>();
        let Some(mut bindings) = bindings.filter(|bindings|
            bindings.iter().all(|binding| self.track_births.permits(binding)))
        else {
            self.steam_launch_readback.clear();
            Self::draw_unavailable_cohort(rows);
            return;
        };
        if !bindings.iter_mut().all(|binding|
            self.steam_launch_readback.bind(binding, now, &ctx)
                && self.game_processes.permits(binding, latest))
        {
            Self::draw_unavailable_cohort(rows);
            return;
        }
        let total = bindings.len();
        for (index, (track, binding)) in tracks.into_iter().zip(bindings).enumerate() {
            let name = numbered_track_label(Some(super::t!("Per-app volume")),
                &track.app_name, index + 1, total);
            let key = binding.row_key();
            let muted = dedicated_mute_confirmed(track, latest.backend, Some(&binding));
            let _ = level(rows, Step { item: None, delta: 0 }, &key,
                if muted { super::icons::SPEAKER_X } else { super::icons::SPEAKER_HIGH },
                &name, track.observed_pulse_volume(), 0, false);
            if track_label_overflows(rows, &name, super::is_steam_skin(&ctx)) {
                draw_track_overflow(rows, &name);
            }
            if muted {
                draw_dedicated_mute_note(rows, &name);
            }
        }
    }

    fn draw_unavailable_cohort(rows: &mut DrawerRows<'_>) {
        let _ = level(rows, Step { item: None, delta: 0 }, "app-volume-unknown",
            super::icons::SPEAKER_HIGH, super::t!("Per-app volume"), None, 0, false);
        rows.note(super::t!("Unavailable"));
    }

    fn reduce(
        &mut self,
        frame: u64,
        shown: Option<&Binding>,
        gesture: Gesture,
        pending: bool,
        proposed: Option<u8>,
    ) -> Option<Intent> {
        if self.last_frame == Some(frame) {
            if self.displayed.as_ref() != shown {
                self.reset();
            }
            return None;
        }
        let consecutive = self.last_frame.and_then(|p| p.checked_add(1)) == Some(frame)
            && self.displayed.as_ref() == shown
            && self.displayed.as_ref().is_some_and(|binding| binding.kind.is_live());
        self.last_frame = Some(frame);
        if !consecutive || shown.is_none() {
            self.reset();
        }
        let shown = shown?;
        self.displayed = Some(shown.clone());
        let directed = match gesture {
            Gesture::Pad { previous, current } => {
                self.clear_gain_pointer();
                let id = shown.row_id();
                consecutive && previous == Some(id) && current == Some(id)
            }
            Gesture::Pointer {
                pressed,
                down,
                released,
                captured,
            } => {
                if pressed {
                    self.pointer_owner = consecutive && captured;
                } else if !captured {
                    self.pointer_owner = false;
                }
                let owns = self.pointer_owner && (down || released);
                if !self.pointer_owner || released || !down {
                    self.clear_gain_pointer();
                }
                owns
            }
        };
        // Gesture cleanup mutates self. Borrow the same visit only after
        // that cleanup, while still establishing it for passive frames.
        let visit = self
            .visit
            .get_or_insert_with(|| Arc::new(AtomicBool::new(true)));
        if !directed || pending {
            return None;
        }
        Some(Intent {
            binding: shown.clone(),
            visit: Arc::clone(visit),
            gain_basis: None, owner_lease: None, write_evidence: None,
            visible_lease: None,
            change: TrackChange::Volume(proposed?.min(100)),
        })
    }

    /// A joined playback with competing or inconsistent games never has a
    /// dedicated target. Preserve the native slider geometry without a value.
    pub(super) fn draw_ambiguous_game(&mut self, rows: &mut DrawerRows<'_>, step: Step) {
        self.retire_steam_launch();
        level(rows, step, "app-volume-ambiguous", super::icons::SPEAKER_HIGH,
            super::t!("Per-app volume"), None, 0, false);
        rows.note(super::t!("No single running game is confirmed. Use the mixer."));
    }

    fn remember_focus(&self,hold:&mut TrackFocusHold,current:Option<Id>,now:Instant){
        hold.remember_gate(self,current,now);
        for gate in self.group_rows.values(){hold.remember_gate(gate,current,now);}
    }
    fn take_focus_hold(&mut self,rows:&DrawerRows<'_>,now:Instant)->TrackFocusHold{
        let mut hold=std::mem::take(&mut self.focus_hold);
        // Only a control repainted in this pass can renew the hold. An old
        // Gate can survive a long pause before the first unavailable sample.
        hold.prepare(rows.focus.current,now);
        hold
    }
    fn finish_focus_hold(&mut self,mut hold:TrackFocusHold,rows:&mut DrawerRows<'_>,
        latest:Option<Publication<'_>>,now:Instant){
        hold.prepare(rows.focus.current,now);
        self.remember_focus(&mut hold,rows.focus.current,now);
        if self.group_rows.is_empty()
            && hold.0.as_ref().is_some_and(|old|
                self.displayed.as_ref().is_some_and(|b| b.row_id() != old.id))
        {
            hold.0 = None;
            self.fresh_direction_after_gap = true;
        }
        if hold.show_missing(rows,latest,now,super::t!("Unavailable")) {
            self.fresh_direction_after_gap = true;
        }
        self.focus_hold=hold;
    }

    /// Production game audio preserves the slider shape even when the raw
    /// publication is absent or ambiguous. No sample must look like 0%.
    pub(super) fn draw_live_game(
        &mut self, rows:&mut DrawerRows<'_>,step:Step,game:AppId,
        latest:Option<Publication<'_>>,usable:bool,pending:bool,
    )->Option<Intent>{
        let now=Instant::now();
        let mut hold=self.take_focus_hold(rows,now);
        if hold.0.as_ref().is_some_and(|old|old.kind!=BindingKind::Steam(game)){hold.0=None;}
        if latest.is_some_and(|p| hold.retire_replaced(p)) { self.fresh_direction_after_gap = true; }
        let intent=self.draw_live_game_inner(rows,step,game,latest,usable,pending);
        // The host synchronizes owner/launch and resets this gate before a
        // different visit. Do not hold an ambiguous/other game's anchor.
        self.finish_focus_hold(hold,rows,latest,now);
        intent
    }
    fn draw_live_game_inner(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        game: AppId,
        latest: Option<Publication<'_>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        let scope = Some(game);
        if let Some(latest)=latest {self.game_processes.observe(latest);}
        let latest = latest.filter(|p| p.backend.is_pulse());
        let grouped=latest.is_some_and(|p|steam_cohort(game,p).is_some()
            ||steam_multi_candidates(game,p).is_some()||steam_partial_readback(game,p).is_some());
        if !grouped && latest.and_then(|p| display(scope, p)).is_none() {
            if self.has_displayed() || self.focus_hold.0.is_some() || !self.fenced_group_tracks.is_empty() {
                self.fresh_direction_after_gap = true;
            }
            self.steam_launch_readback.clear();
            if let Some(latest) = latest {
                self.track_births.observe(latest);
                self.observe_cohort_gain_gap(game, latest);
            }
            self.reset();
            level(rows, step, "app-volume-unknown", super::icons::SPEAKER_HIGH,
                super::t!("Per-app volume"), None, 0, false);
            rows.note(super::t!("Cannot read audio output."));
            return None;
        }
        self.draw(rows, step, scope, latest, usable, pending)
    }

    /// Same dedicated row for a uniquely owned local shortcut, including
    /// profile=None. No default-sink fallback.
    pub(super) fn draw_live_shortcut(
        &mut self,rows:&mut DrawerRows<'_>,step:Step,authority:Option<&ShortcutAuthority>,
        latest:Option<Publication<'_>>,usable:bool,pending:bool,
    )->Option<Intent>{
        let now=Instant::now();
        let mut hold=self.take_focus_hold(rows,now);
        if !authority.is_some_and(|a|a.is_live() && hold.0.as_ref().is_none_or(|old|
            old.kind==BindingKind::Shortcut(a.clone()))){hold.0=None;}
        if latest.is_some_and(|p| hold.retire_replaced(p)) { self.fresh_direction_after_gap = true; }
        let intent=self.draw_live_shortcut_inner(rows,step,authority,latest,usable,pending);
        self.finish_focus_hold(hold,rows,latest,now);
        intent
    }

    fn draw_live_shortcut_inner(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        authority: Option<&ShortcutAuthority>,
        latest: Option<Publication<'_>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        self.steam_launch_readback.clear();
        if let Some(latest) = latest {
            self.game_processes.observe(latest);
            self.track_births.observe(latest);
        }
        if let Some((authority, latest)) = authority.zip(latest) {
            if authority.matches_scope(latest.owner) && authority.is_live()
                && let Some(tracks) = shortcut_cohort(authority.identity, latest)
            {
                return self.draw_cohort(rows, step, latest, tracks,
                    BindingKind::Shortcut(authority.clone()),None,usable,pending);
            }
        }
        if !self.group_rows.is_empty() || !self.fenced_group_tracks.is_empty() {
            self.fresh_direction_after_gap = true;
        }
        self.clear_group();
        let selected = authority.zip(latest)
            .and_then(|(authority, latest)| select_shortcut(authority, latest).map(|binding| (binding, latest)));
        let Some((binding, latest)) = selected else {
            if self.displayed.is_some() || self.focus_hold.0.is_some() {
                self.fresh_direction_after_gap = true;
            }
            self.reset();
            level(rows, step, "shortcut-volume-unknown", super::icons::SPEAKER_HIGH,
                super::t!("Per-app volume"), None, 0, false);
            rows.note(super::t!("Unavailable"));
            return None;
        };
        let stream = shortcut_stream(match &binding.kind {
            BindingKind::Shortcut(lease) => lease.identity,
            _ => unreachable!(),
        }, latest)?;
        let name = format!("{} · {}", super::t!("Per-app volume"), stream.app_name);
        // Only a receipt for this exact row may be described as applying by
        // the host. An unrelated pending operation merely blocks input.
        if !self.track_births.permits(&binding) {
            if self.displayed.is_some() || self.focus_hold.0.is_some() {
                self.fresh_direction_after_gap = true;
            }
            self.reset();
            level(rows,step,"shortcut-volume-unknown",super::icons::SPEAKER_HIGH,
                super::t!("Per-app volume"),None,0,false);
            rows.note(super::t!("Unavailable"));
            return None;
        }
        let ctx = rows.ui.ctx().clone();
        let fresh_direction = fresh_gain_direction(&ctx, step);
        let intent = self.draw_stream(rows,step,stream,latest.backend,&name,Some(binding),
            usable,"app-volume-readonly:shortcut",pending,false,
            !self.fresh_direction_after_gap || fresh_direction);
        if intent.as_ref().is_some_and(|i| matches!(i.change, TrackChange::Volume(_))) && fresh_direction {
            self.fresh_direction_after_gap = false;
        }
        intent
    }

    /// Reuse exactly the existing `level` widget (not a second focus/slider
    /// implementation). Its permissive drag calculation is only a proposal.
    pub(super) fn draw(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        playing: Option<AppId>,
        latest: Option<Publication<'_>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        let Some(latest) = latest else {
            if self.has_displayed() || self.focus_hold.0.is_some() || !self.fenced_group_tracks.is_empty() {
                self.fresh_direction_after_gap = true;
            }
            self.steam_launch_readback.clear();
            self.reset();
            return None;
        };
        self.game_processes.observe(latest);
        self.track_births.observe(latest);
        if let Some(game)=playing{
            self.observe_cohort_gain_gap(game, latest);
            if let Some(tracks)=steam_cohort(game,latest){
                return self.draw_cohort(rows,step,latest,tracks,BindingKind::Steam(game),None,usable,pending);
            }
            if let Some((tracks,cohort))=steam_multi_candidates(game,latest){
                return self.draw_cohort(rows,step,latest,tracks,BindingKind::Steam(game),Some(cohort),usable,pending);
            }
            if let Some(tracks) = steam_partial_readback(game, latest) {
                self.draw_partial_readback(rows, game, latest, tracks);
                return None;
            }
        }
        if !self.group_rows.is_empty() || !self.fenced_group_tracks.is_empty() {
            self.fresh_direction_after_gap = true;
        }
        self.clear_group();
        let Some(stream) = display(playing, latest) else {
            if self.displayed.is_some() || self.focus_hold.0.is_some() {
                self.fresh_direction_after_gap = true;
            }
            self.steam_launch_readback.clear();
            self.reset();
            return None;
        };
        let ctx = rows.ui.ctx().clone();
        let candidate = select(playing, latest).filter(|binding| self.track_births.permits(binding));
        if candidate.is_none() { self.steam_launch_readback.clear(); }
        let presentation = candidate
            .and_then(|mut binding| self.steam_launch_readback.bind(&mut binding, Instant::now(), &ctx)
                .then_some(binding))
            .filter(|binding| self.game_processes.permits(binding, latest));
        // A retired or unverified dedicated process must not retain even a
        // read-only percentage or stale name. General mixer rows remain
        // independently readable through their own explicit inventory.
        let Some(presentation)=presentation else {
            if self.displayed.is_some() || self.focus_hold.0.is_some() {
                self.fresh_direction_after_gap = true;
            }
            self.reset();
            level(rows,step,"app-volume-unknown",super::icons::SPEAKER_HIGH,
                super::t!("Per-app volume"),None,0,false);
            rows.note(super::t!("Unavailable"));
            return None;
        };
        let name = if has_label(stream) {
            format!(
                "{} \u{00b7} {}",
                super::t!("Per-app volume"),
                stream.app_name
            )
        } else {
            super::t!("Per-app volume").to_owned()
        };
        let fresh_direction = fresh_gain_direction(&ctx, step);
        let intent = self.draw_stream(rows,step,stream,latest.backend,&name,Some(presentation),
            usable,"app-volume-readonly:game",pending,false,
            !self.fresh_direction_after_gap || fresh_direction);
        if intent.as_ref().is_some_and(|i| matches!(i.change, TrackChange::Volume(_))) && fresh_direction {
            self.fresh_direction_after_gap = false;
        }
        intent
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_stream(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        stream: &AppAudioStream,
        backend: StreamBackend,
        name: &str,
        presentation: Option<Binding>,
        usable: bool,
        readonly_key: &str,
        pending: bool,
        show_mute: bool,
        allow_direction: bool,
    ) -> Option<Intent> {
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        if let (Some(old), Some(new)) = (self.displayed.as_ref(), presentation.as_ref())
            && route_changed(old, new)
        {
            self.fresh_direction_after_gap = true;
        }
        let fresh_direction = fresh_gain_direction(&ctx, step);
        let direction_allowed = allow_direction && (!self.fresh_direction_after_gap || fresh_direction);
        // A transient action budget is not loss of the exact observed row.
        // Keep its focus registration and readout separate from the live
        // execution binding: no gesture or receipt may survive this gate.
        let key = presentation.as_ref().map_or_else(
            || readonly_key.to_owned(),
            Binding::row_key,
        );
        let current = backend.is_pulse().then(|| stream.observed_pulse_volume()).flatten();
        // A dedicated gain control has no mute authority. Present only the
        // mute bit of the very stream admitted for this frame's gain row;
        // a transient action budget must not hide a certified mute readback.
        let dedicated_muted = !show_mute && dedicated_mute_confirmed(stream, backend, presentation.as_ref());
        let (window_focused, pressed, down, released, pointer, press_origin) = ctx.input(|i| {
            (
                i.raw.focused && i.viewport().focused != Some(false)
                    && i.viewport().minimized != Some(true)
                    && !i.raw.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))),
                i.pointer.button_pressed(egui::PointerButton::Primary),
                i.pointer.primary_down(),
                i.pointer.button_released(egui::PointerButton::Primary),
                i.pointer.interact_pos(),
                i.pointer.press_origin(),
            )
        });
        // Keep the observed value and logical focus on blur, not the
        // executable binding. A left/right repeat after focus returns must
        // not inherit the old window's gesture.
        let mixer_blurred = show_mute && !window_focused;
        if mixer_blurred && self.displayed.is_some() {
            self.fresh_direction_after_gap = true;
        }
        let binding = presentation.as_ref()
            .filter(|_| usable && rows.active && !mixer_blurred)
            .cloned();
        let pointer_frame = pressed || down || released;
        // Pointer ownership and controller direction must not be combined.
        // Keep capture possible while this same stream has pending readback.
        let level_step = if !usable || mixer_blurred || pointer_frame
            || (step.delta > 0 && current.is_some_and(|pct| pct > 100))
        {
            Step {
                item: None,
                delta: 0,
            }
        } else {
            step
        };
        let steam_skin = super::is_steam_skin(&ctx);
        let surface = TrackSurface::current(rows);
        let same_surface = self.surface == Some(surface);
        let label_overflows = track_label_overflows(rows, name, steam_skin);
        let gain_height = if steam_skin { 64.0 } else { 80.0 };
        let gain_control = control_rect(rows, gain_height);
        let gain_geometry = control_geometry(rows, gain_height);
        let needs_whole_gain = self.group_member || presentation.as_ref()
            .is_some_and(|b| matches!(&b.kind, BindingKind::Shortcut(_)));
        let known_gain = current.is_some() && presentation.is_some() && rows.active;
        let gain_present = known_gain && (!needs_whole_gain || gain_geometry.is_some());
        if known_gain && !gain_present && rows.ui.is_enabled() && !ctx.will_discard() {
            // The next proved game track may be beyond the fold. Register
            // only its exact logical ID and content bounds for D-pad reveal.
            // No hit area, step, pointer response or write lease comes from
            // this registration; the live widget still needs the whole row.
            let rect = control_rect(rows, gain_height);
            let _ = rows.focus.item(rows.ui, qa_id(&key), rect, egui::Rect::NOTHING, rows.place);
        }
        let gain_enabled = gain_present && binding.is_some();
        let focus_before_gain = (rows.focus.current, rows.focus.by_pointer);
        let proposed = super::level_with_contact_rect(
            rows,
            level_step,
            &key,
            if dedicated_muted { super::icons::SPEAKER_X } else { super::icons::SPEAKER_HIGH },
            name,
            current,
            0,
            gain_present,
            Some(gain_control),
        );
        // A retained egui response from a previously actionable slider
        // is not a current gain observation. Retire the gain lease even
        // if an independently observed mute keeps this track selected.
        let gain_response = gain_enabled.then(|| ctx.read_response(qa_id(&key))).flatten();
        let gain_rect = gain_geometry.filter(|_| gain_response.is_some());
        if label_overflows {
            draw_track_overflow(rows, name);
        }
        if dedicated_muted {
            // Not a control: no focus ID, response, action, or mute lease.
            // Steam's generic per-app level has no leading glyph, so paint
            // the mute icon here as well as retaining the actual gain.
            draw_dedicated_mute_note(rows, name);
        }
        let mute = stream.observed_pulse_mute().filter(|_| backend.is_pulse());
        let mute_id = qa_id(&format!("{key}:mute"));
        let mute_label = super::t!("Muted");
        let mute_value = match mute {
            Some(true) => super::t!("On"),
            Some(false) => super::t!("Off"),
            None => super::t!("Unavailable"),
        };
        let mute_present = mute.is_some() && rows.active
            && presentation.as_ref().is_some_and(|b| matches!(&b.kind, BindingKind::Mixer));
        let mute_enabled = mute_present && binding.is_some();
        let mute_geometry = control_geometry(rows, if steam_skin { 48.0 } else if rows.open_style { 56.0 } else { 50.0 });
        let (mute_activated, mute_readback_visible) = if show_mute && mute_present {
            // The gain header can scroll completely offscreen while this
            // independent action remains visible. Keep the mute verb and the
            // already-numbered track name at the beginning of its label;
            // long names may elide, but the separate state and ID do not change.
            let named_mute = format!("{mute_label} \u{00b7} {name}");
            draw_mixer_mute_button(rows, mute_id, &named_mute, mute_value)
        } else {
            if show_mute {
                rows.note(&format!("{mute_label}: {mute_value}"));
            }
            (false, false)
        };
        let mute_response = (show_mute && mute_enabled && mute_readback_visible)
            .then(|| ctx.read_response(mute_id)).flatten();
        let mute_rect = mute_geometry.filter(|_| mute_response.is_some());
        let (gain_rect, mute_rect) = separate_mixer_contact_regions(
            gain_rect, mute_rect, ctx.pixels_per_point());
        let gain_visible = gain_rect.is_some();
        let mute_visible = mute_rect.is_some();
        let consecutive = self.last_frame.and_then(|old| old.checked_add(1)) == Some(frame)
            && self.displayed.as_ref() == binding.as_ref()
            && self.displayed.as_ref().is_some_and(|b| b.kind.is_live());
        // Egui interaction can be awarded using the preceding pass. A row
        // reflow (including a different same-name stream retiring above it)
        // must end capture rather than apply an old press to the moved track.
        let gain_same = same_surface && gain_visible && self.gain_rect == gain_rect;
        let mute_same = same_surface && mute_visible && self.mute_rect == mute_rect;
        let observation = ControlObservation {
            gain_visible,
            observed_mute: mute,
            mute_visible,
        };
        let (gain_continuous, mute_continuous) =
            self.control_observation.continues(observation, consecutive && same_surface);
        if !gain_continuous {
            self.clear_gain_pointer();
        }
        if !mute_continuous {
            self.clear_mute_pointer();
        }
        if !gain_same {
            self.clear_gain_pointer();
            // A logical track can keep focus, but no previously painted
            // control geometry (including full-mixer reflow) owns a write.
            revoke(&mut self.gain_visible);
        }
        if !mute_same {
            self.clear_mute_pointer();
            revoke(&mut self.mute_visible);
        }
        let in_gain = pointer.zip(gain_rect).is_some_and(|(pos, rect)| rect.contains(pos));
        let in_mute = pointer.zip(mute_rect).is_some_and(|(pos, rect)| rect.contains(pos));
        let prior_gain_contact = self.pointer_owner.then_some(self.gain_contact).flatten();
        let prior_mute_contact = self.mute_pointer_owner.then_some(self.mute_contact).flatten();
        let prev_gain_pos = self.gain_pointer_pos;
        let (gain_contact, gain_moved, mute_contact, mute_released_ok) = if !window_focused {
            (None, false, None, false)
        } else {
            ctx.input(|i| {
                let events = &i.events;
                let gain_contact = gain_rect.and_then(|rect| {
                    let contains = |pos| rect.contains(pos);
                    if pressed {
                        if prior_gain_contact.is_some() || !press_origin.is_none_or(contains) {
                            return None;
                        }
                        track_drag_contact(events, None, true, released, contains)
                    } else if down {
                        let prior = prior_gain_contact?;
                        track_drag_contact(events, Some(prior), false, false, contains)
                    } else {
                        None
                    }
                });
                let gain_moved = if pressed {
                    gain_contact.is_some()
                } else {
                    gain_contact.zip(prev_gain_pos).zip(pointer).is_some_and(
                        |((contact, previous), now)| new_track_motion(events, contact, previous, now),
                    )
                };
                let mute_contact = mute_rect.and_then(|rect| {
                    let contains = |pos| rect.contains(pos);
                    if pressed {
                        if prior_mute_contact.is_some() || !press_origin.is_none_or(contains) {
                            return None;
                        }
                        track_drag_contact(events, None, true, released, contains)
                    } else if down {
                        let prior = prior_mute_contact?;
                        track_drag_contact(events, Some(prior), false, false, contains)
                    } else if released {
                        prior_mute_contact
                    } else {
                        None
                    }
                });
                let mute_released_ok = released
                    && mute_rect.zip(mute_contact).is_some_and(|(rect, contact)| {
                        mute_release_matches(events, contact, rect, pressed)
                    });
                (gain_contact, gain_moved, mute_contact, mute_released_ok)
            })
        };
        let captured = pointer_frame && gain_continuous && gain_same && in_gain && gain_contact.is_some()
            && if pressed {
                gain_response.as_ref().is_some_and(|r| r.is_pointer_button_down_on() || r.clicked())
            } else {
                prior_gain_contact == gain_contact && gain_response.is_some()
            };
        // A generic full-row slider can assign pointer focus before it
        // reports that a clamped value was unchanged, even when another
        // row owned the primary down. Restore the prior focus in that case.
        if show_mute && (mixer_blurred || (pointer_frame && !captured))
            && rows.focus.by_pointer
            && rows.focus.current == Some(qa_id(&key))
            && rows.focus.current != focus_before_gain.0
        {
            (rows.focus.current, rows.focus.by_pointer) = focus_before_gain;
        }
        let gesture = if pointer_frame {
            Gesture::Pointer {
                pressed,
                down,
                released,
                captured,
            }
        } else {
            Gesture::Pad {
                previous: step.item,
                current: rows.focus.current,
            }
        };
        let leased = binding.as_ref().filter(|_| gain_visible || mute_visible);
        // A stable logical track can keep focus through a list reorder, but
        // a moved row, new scale or viewport must paint before it accepts a fresh step.
        // A held slider still paints an absolute proposal every frame; require
        // a real motion event for the bound contact so readback cannot replay.
        let proposed = if pointer_frame {
            if captured && gain_moved {
                if show_mute {
                    self.mixer_gain_endpoint.filter(proposed, current)
                } else {
                    proposed
                }
            } else {
                None
            }
        } else {
            proposed.filter(|_| gain_continuous && gain_same && direction_allowed)
        };
        let mut volume = self.reduce(frame, leased, gesture, pending, proposed);
        if volume.is_some() && !pointer_frame && fresh_direction {
            self.fresh_direction_after_gap = false;
        }
        if self.pointer_owner && gain_visible && let Some(contact) = gain_contact {
            self.gain_contact = Some(contact);
            if pressed || gain_moved {
                self.gain_pointer_pos = pointer;
                if show_mute && let Some(TrackChange::Volume(pct)) = volume.as_ref().map(|i| i.change) {
                    self.mixer_gain_endpoint.record(pct);
                }
            }
        } else {
            self.clear_gain_pointer();
        }
        self.surface = Some(surface);
        self.gain_rect = gain_rect;
        self.mute_rect = mute_rect;
        self.control_observation = observation;
        if !gain_visible {
            self.clear_gain_pointer();
            revoke(&mut self.gain_visible);
        } else if let Some(intent) = volume.as_mut() {
            // The nudge target came from this painted percentage. Reusing it
            // against a newer mixer read would undo an intervening level
            // change even though the exact route and numeric ID still match.
            intent.gain_basis = Some(GainBasis {
                painted: current?,
                mute,
                relative: !pointer_frame,
            });
            intent.visible_lease = Some(Arc::clone(self.gain_visible
                .get_or_insert_with(|| Arc::new(AtomicBool::new(true)))));
        }
        if !mute_visible {
            revoke(&mut self.mute_visible);
        }
        let mute_began = pressed && mute_continuous && mute_same && in_mute && mute_contact.is_some()
            && mute_response.as_ref().is_some_and(|r| r.is_pointer_button_down_on() || r.clicked());
        let mute_continued = !pressed && down && mute_continuous && mute_same && in_mute
            && prior_mute_contact.is_some() && mute_contact == prior_mute_contact
            && mute_response.is_some();
        let pointer_mute = mute_continuous && mute_same && released && mute_released_ok
            && (if pressed { mute_began } else { prior_mute_contact.is_some() })
            && mute_response.is_some_and(|r| r.clicked());
        let pad_mute = same_surface && !pointer_frame
            && step.item == Some(mute_id) && rows.focus.current == Some(mute_id);
        if mute_visible && down && !released && (mute_began || mute_continued) {
            self.mute_pointer_owner = true;
            self.mute_contact = mute_contact;
        } else {
            self.clear_mute_pointer();
        }
        if mute_continuous && mute_same && !pending && mute_activated && (pointer_mute || pad_mute)
            && let (Some(binding), Some(visit), Some(was)) = (leased, self.visit.as_ref(), mute)
        {
            return Some(Intent {
                binding: binding.clone(),
                visit: Arc::clone(visit),
                gain_basis: None, owner_lease: None, write_evidence: None,
                visible_lease: Some(Arc::clone(self.mute_visible
                    .get_or_insert_with(|| Arc::new(AtomicBool::new(true))))),
                change: TrackChange::Mute { was, set: !was },
            });
        }
        volume
    }
}

/// Multiple distinct pointer positions can clamp to the same endpoint.
/// Submit it once per continuous visit to that endpoint, even while the
/// observed value is still catching up. A different proposal, lost capture,
/// or a new contact must not inherit that suppression.
#[derive(Default)]
struct MixerGainEndpoint(Option<u8>);

impl MixerGainEndpoint {
    fn filter(&mut self, proposed: Option<u8>, observed: Option<u8>) -> Option<u8> {
        // A None from level at a valid point means the proposal matched
        // the current readback; it is not itself a new executable write.
        if proposed.or(observed) != self.0 {
            self.0 = None;
        }
        proposed.filter(|pct| Some(*pct) != self.0)
    }

    fn record(&mut self, pct: u8) {
        self.0 = matches!(pct, 0 | 100).then_some(pct);
    }
}

fn track_drag_contact(
    events: &[egui::Event],
    prior: Option<TrackContact>,
    pressed: bool,
    allow_trailing_pointer_gone: bool,
    contains: impl Fn(egui::Pos2) -> bool,
) -> Option<TrackContact> {
    use egui::{Event, TouchPhase};
    let mut touched = false;
    let mut contact = None;
    let mut ended = false;
    let mut started = false;
    let mut mouse_start = None;
    for e in events {
        match *e {
            Event::WindowFocused(false) => return None,
            Event::PointerGone if !(allow_trailing_pointer_gone && ended) => return None,
            Event::PointerGone => {}
            Event::Touch { device_id, id, phase, pos, .. } => {
                touched = true;
                let actual = TrackContact::Touch(device_id, id);
                if contact.is_some_and(|value| value != actual) || ended {
                    return None;
                }
                contact = Some(actual);
                match phase {
                    TouchPhase::Start if !started && pressed && prior.is_none() && contains(pos) => {
                        started = true;
                    }
                    TouchPhase::Move if (prior == Some(actual) || started) && contains(pos) => {}
                    TouchPhase::End if (prior == Some(actual) || started) && contains(pos) => {
                        ended = true;
                    }
                    _ => return None,
                }
            }
            Event::PointerMoved(pos) => {
                if (prior.is_some() || started || mouse_start.is_some()) && !contains(pos) {
                    return None;
                }
            }
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                if prior.is_some() || !contains(pos) || mouse_start.replace(pos).is_some() {
                    return None;
                }
            }
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                if (prior.is_some() || started || mouse_start.is_some()) && !contains(pos) {
                    return None;
                }
            }
            _ => {}
        }
    }
    if touched {
        return contact.filter(|actual| started || prior == Some(*actual));
    }
    if pressed {
        mouse_start.filter(|pos| contains(*pos)).map(|_| TrackContact::Mouse)
    } else {
        prior
    }
}

fn new_track_motion(
    events: &[egui::Event],
    contact: TrackContact,
    previous: egui::Pos2,
    now: egui::Pos2,
) -> bool {
    previous != now && events.iter().any(|event| match (contact, event) {
        (TrackContact::Mouse, egui::Event::PointerMoved(pos)) => *pos == now,
        (TrackContact::Touch(device, touch), egui::Event::Touch {
            device_id, id, phase: egui::TouchPhase::Move, pos, ..
        }) => *device_id == device && *id == touch && *pos == now,
        _ => false,
    })
}

fn mute_release_matches(
    events: &[egui::Event],
    contact: TrackContact,
    rect: egui::Rect,
    allow_start: bool,
) -> bool {
    use egui::{Event, TouchPhase};
    let mut primary_release = 0_u32;
    let mut touch_end = 0_u32;
    let mut active = !allow_start;
    for event in events {
        match *event {
            Event::WindowFocused(false) => return false,
            Event::PointerGone => {
                if matches!(contact, TrackContact::Mouse) || primary_release == 0 || touch_end == 0 {
                    return false;
                }
            }
            Event::PointerMoved(pos) => {
                if active && !rect.contains(pos) {
                    return false;
                }
            }
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                if !rect.contains(pos) {
                    return false;
                }
                primary_release += 1;
            }
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                if !allow_start || !rect.contains(pos) {
                    return false;
                }
                active = true;
            }
            Event::Touch { device_id, id, phase, pos, .. } => {
                if contact != TrackContact::Touch(device_id, id) || !rect.contains(pos) {
                    return false;
                }
                match phase {
                    TouchPhase::Start if allow_start => active = true,
                    TouchPhase::Move if active => {}
                    TouchPhase::End if active => touch_end += 1,
                    _ => return false,
                }
            }
            _ => {}
        }
    }
    primary_release == 1 && match contact {
        TrackContact::Mouse => touch_end == 0,
        TrackContact::Touch(..) => touch_end == 1,
    }
}

// The native view writes a per-frame stamp from the same accepted input
// drain as its directional Step. Raw keyboard edges are checked separately
// (a held repeat is never evidence). A simultaneous pointer is independent.
pub(in crate::bigpicture) fn stamp_gain_direction(ctx: &egui::Context, delta: i32) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| data.insert_temp(Id::new("qam-fresh-game-gain-direction"), (frame, delta)));
}

fn fresh_gain_direction(ctx: &egui::Context, step: Step) -> bool {
    use egui::Key;
    let key = match step.delta.signum() {
        -1 => Key::ArrowLeft,
        1 => Key::ArrowRight,
        _ => return false,
    };
    let frame = ctx.cumulative_frame_nr();
    let native = ctx.data(|data| data.get_temp::<(u64, i32)>(Id::new("qam-fresh-game-gain-direction")))
        == Some((frame, step.delta.signum()));
    ctx.input(|i| !i.pointer.primary_down() && !i.pointer.button_released(egui::PointerButton::Primary)
        && (native || i.raw.events.iter().any(|event| matches!(event,
            egui::Event::Key { key: current, pressed: true, repeat: false, .. } if *current == key))))
}

/// Paint facts for two independent controls on one exact track. The sibling
/// may keep the track binding alive through an unavailable sample, but cannot
/// carry either control's gesture. A changed mute readback also changes the
/// meaning of a held gain/mute edit, even with identical geometry and route.
#[derive(Clone, Copy, Default)]
struct ControlObservation {
    gain_visible: bool,
    observed_mute: Option<bool>,
    mute_visible: bool,
}

impl ControlObservation {
    fn continues(self, next: Self, stable_row: bool) -> (bool, bool) {
        let stable_mute = stable_row && self.observed_mute == next.observed_mute;
        (
            stable_mute && self.gain_visible && next.gain_visible,
            stable_mute && self.mute_visible && next.mute_visible
                && next.observed_mute.is_some(),
        )
    }
}

fn revoke(lease: &mut Option<Arc<AtomicBool>>) {
    if let Some(lease) = lease.take() {
        lease.store(false, Ordering::Release);
    }
}

/// Presentation facts, not track authority. Inventory can change vertical
/// positions without moving the current track to a different surface.
#[derive(Clone, Copy, PartialEq)]
struct TrackSurface {
    viewport: egui::ViewportId,
    pixels_per_point: u32,
    content: egui::Rect,
    scale: u32,
    width: u32,
}

impl TrackSurface {
    fn current(rows: &DrawerRows<'_>) -> Self {
        let ctx = rows.ui.ctx();
        Self {
            viewport: ctx.viewport_id(),
            pixels_per_point: ctx.pixels_per_point().to_bits(),
            content: ctx.content_rect(),
            scale: rows.s.to_bits(),
            width: rows.span.span().to_bits(),
        }
    }
}

fn numbered_track_label(role: Option<&str>, name: &str, ordinal: usize, total: usize) -> String {
    // The common name may be elided; the distinction must not live at its end.
    // The number stays presentation-only. Binding continues to own the ID.
    match role {
        Some(role) => format!("{ordinal}/{total} \u{00b7} {role} \u{00b7} {name}"),
        None => format!("{ordinal}/{total} \u{00b7} {name}"),
    }
}

/// The callers have already selected and checked presentation authority.
/// Recheck the exact stream fingerprint rather than guessing from its label,
/// gain, legacy Boolean, or a different stream in the same app's cohort.
fn dedicated_mute_confirmed(
    stream: &AppAudioStream,
    backend: StreamBackend,
    presentation: Option<&Binding>,
) -> bool {
    backend == StreamBackend::ObservedPulseSinkInput
        && stream.observed_pulse_mute() == Some(true)
        && presentation.is_some_and(|binding| {
            !matches!(&binding.kind, BindingKind::Mixer)
                && binding.kind.is_live()
                && binding.owner.is_some()
                && numeric_id(&stream.stream_id) == Some(binding.numeric_id)
                && stream.stream_id == binding.numeric_id.to_string()
                && stream.app_id == binding.app_id
                && stream.app_name == binding.app_name
                && stream.binary_name == binding.binary_name
                && stream.pulse_receipt.is_some_and(|receipt| {
                    receipt.same_track(binding.receipt) && receipt.secure_process().is_some()
                })
        })
}

fn mute_galley_extent(galley: &egui::Galley) -> egui::Rect {
    if galley.mesh_bounds.is_positive() && galley.mesh_bounds.is_finite() {
        galley.rect.union(galley.mesh_bounds)
    } else { galley.rect }
}

/// The observed mute bit is independently actionable. Keep the same Steam
/// action surface/geometry, but measure the actual no-wrap value galley once.
/// The generic action painter's advance-width column can cut the state's
/// overhanging/rounded glyph edges even with ample remaining row width.
fn draw_mixer_mute_button(rows: &mut DrawerRows<'_>, id: Id, label: &str, value: &str) -> (bool, bool) {
    use egui::{Align2, Color32, Rect, pos2};
    use super::{paint, steam_skin_panels as panels, w};
    let icon = super::icons::SPEAKER_HIGH;
    if !super::is_steam_skin(rows.ui.ctx()) {
        return (super::qa_button(rows, id, icon, label, value, false), true);
    }

    // Identical row advance, bleed, focus ID and hit registration to qa_button.
    let rect = super::steam_qam_field_rect(rows, 48.0);
    let s = if rows.s.is_finite() && rows.s > 0.0 { rows.s.clamp(0.25, 4.0) } else { 1.0 };
    let palette = panels::SteamSkinPalette::steam_deck_dark();
    let p = rows.ui.painter().with_clip_rect(rows.clip.intersect(rows.ui.clip_rect()));
    let pad = (16.0 * s).min(rect.width() * 0.1);
    let left = rect.left() + pad;
    let right = rect.right() - pad;
    let width = (right - left).max(0.0);
    let icon_w = (28.0 * s).min(width * 0.23);
    let label_left = left + icon_w;
    let gap = (8.0 * s).min(width * 0.05);

    // The measured ink/mesh and the logical layout box both belong to the
    // value; reserve their union plus a physical pixel of slack on each edge.
    let state = p.layout_no_wrap(value.to_owned(), w::font_medium(14.0 * s), Color32::PLACEHOLDER);
    let extent = mute_galley_extent(&state);
    let pixel = 1.0 / p.pixels_per_point().max(1.0);
    let state_left = right - extent.width() - 2.0 * pixel;
    let state_cell = Rect::from_min_max(pos2(state_left, rect.top()), pos2(right, rect.bottom()));
    let label_cell = Rect::from_min_max(pos2(label_left, rect.top()), pos2(state_left - gap, rect.bottom()));
    let state_origin = pos2(right - pixel - extent.right(), rect.center().y - extent.center().y);
    let state_bounds = extent.translate(state_origin.to_vec2());
    let state_fits = rect.is_finite() && rect.is_positive() && !state.elided
        && state.mesh_bounds.is_positive() && state.mesh_bounds.is_finite()
        && label_cell.is_positive() && state_cell.contains_rect(state_bounds)
        && extent.height() + 2.0 * pixel <= rect.height();

    // The name can elide, unlike On/Off. Keep the same complete verb/ordinal
    // prefix and leave measured overhang room rather than clipping glyphs at
    // the new state boundary. Only re-layout on a real extent mismatch.
    let label_available = (label_cell.width() - 2.0 * pixel).max(0.0);
    let mut budget = label_available;
    let mut label_layout = None;
    for _ in 0..3 {
        if budget < 1.0 { break; }
        let galley = paint::layout_line(&p, label, w::font_medium(15.0 * s),
            palette.text_primary, budget);
        let bounds = mute_galley_extent(&galley);
        if galley.mesh_bounds.is_positive() && galley.mesh_bounds.is_finite()
            && bounds.width() <= label_available && bounds.height() <= label_cell.height()
        {
            label_layout = Some((galley, bounds));
            break;
        }
        budget -= (bounds.width() - label_available).max(pixel);
    }
    let fits = state_fits && label_layout.is_some();
    let clip = if rows.active && fits { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
    if hit.focused {
        panels::paint_qam_focused_surface(&p, rect,
            paint::radius(rect.width().min(rect.height()) * 0.5), s);
    } else {
        panels::paint_qam_field_surface(&p, rect, false, s);
    }
    paint::qa_record_control(&p, rect, label);
    let fg = palette.text_primary;
    let value_fg = if hit.focused { palette.text_primary } else { palette.text_secondary };
    let glyph = Rect::from_min_max(pos2(left, rect.top()), pos2(label_left, rect.bottom()));
    if glyph.is_positive() {
        paint::line(&p.with_clip_rect(glyph.intersect(p.clip_rect())),
            glyph.left_center(), Align2::LEFT_CENTER, icon, w::font(19.0 * s), fg, glyph.width());
    }
    if let Some((galley, bounds)) = label_layout {
        let origin = pos2(label_cell.left() + pixel - bounds.left(), rect.center().y - bounds.center().y);
        let pos = origin + galley.rect.min.to_vec2();
        paint::line_galley(&p.with_clip_rect(label_cell.intersect(p.clip_rect())),
            pos, Align2::LEFT_TOP, label, galley, fg);
    }
    if state_fits {
        // Reuse the exact galley, no second width-constrained layout. Anchor
        // its actual ink envelope wholly inside the separate state cell.
        let state_p = p.with_clip_rect(state_cell.intersect(p.clip_rect()));
        let logical_top_left = state_origin + state.rect.min.to_vec2();
        paint::line_galley(&state_p, logical_top_left, Align2::LEFT_TOP, value, state, value_fg);
    }
    // The existing complete row lease still gates actual interaction. Also
    // refuse a state whose real value ink is not fully visible on this pass.
    let readback_visible = fits && p.clip_rect().contains_rect(state_bounds);
    (hit.activated && readback_visible, readback_visible)
}

fn draw_dedicated_mute_note(rows: &mut DrawerRows<'_>, name: &str) {
    // Prefix status and the existing recovery route before a possibly long
    // app label; the numbered name ties this note to the correct cohort row.
    // Reserve only the actual text height; the clipped painter registers no hit.
    let s = rows.s;
    let p = rows.ui.painter().with_clip_rect(rows.clip.intersect(rows.ui.clip_rect()));
    let color = rows.theme.text_dim;
    let text = format!("{} · {} · {name}", super::t!("Muted"),
        super::t!("Use the mixer to unmute."));
    let mut job = egui::text::LayoutJob::simple(text, super::w::font(17.5 * s),
        color, (rows.span.span() - 36.0 * s).max(1.0));
    job.wrap.max_rows = 4;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    let galley = p.layout_job(job);
    let height = galley.size().y.max(22.0 * s);
    p.text(egui::pos2(rows.span.min + 4.0 * s, rows.y),
        egui::Align2::LEFT_TOP, super::icons::SPEAKER_X, super::w::font(22.0 * s), color);
    p.galley(egui::pos2(rows.span.min + 32.0 * s, rows.y), galley, color);
    rows.y += height + 16.0 * s;
}

fn track_label_overflows(rows: &DrawerRows<'_>, name: &str, steam_skin: bool) -> bool {
    let s = rows.s;
    // Match the existing level header in each skin, including Steam's bleed
    // and the fixed space reserved for the current readback.
    let (width, font) = if steam_skin {
        let bleed = super::steam_skin_panels::QAM_CONTENT_PAD_X * s;
        ((rows.span.span() + 2.0 * bleed - 104.0 * s).max(24.0),
            super::w::font_semibold(16.0 * s))
    } else {
        ((rows.span.span() - 120.0 * s).max(1.0), super::w::font_semibold(20.5 * s))
    };
    super::paint::text_width(rows.ui.painter(), name, font) > width
}

fn draw_track_overflow(rows: &mut DrawerRows<'_>, name: &str) {
    // A passive, scrollable continuation: no added focus target or exported
    // metadata, no conditional geometry based on which control has focus.
    let s = rows.s;
    let p = rows.ui.painter().with_clip_rect(rows.clip.intersect(rows.ui.clip_rect()));
    let mut job = egui::text::LayoutJob::simple(name.to_owned(), super::w::font(17.5 * s),
        rows.theme.text_dim, (rows.span.span() - 8.0 * s).max(1.0));
    job.wrap.max_rows = 4;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    let galley = p.layout_job(job);
    let pos = egui::pos2(rows.span.min + 4.0 * s, rows.y);
    rows.y += galley.size().y + 16.0 * s;
    p.galley(pos, galley, rows.theme.text_dim);
}

fn control_rect(rows: &DrawerRows<'_>, height: f32) -> egui::Rect {
    // Match the live widget's inner row, without the Steam paint bleed.
    egui::Rect::from_min_size(egui::pos2(rows.span.min, rows.y),
        egui::vec2(rows.span.span(), height * rows.s))
}

fn control_geometry(rows: &DrawerRows<'_>, height: f32) -> Option<egui::Rect> {
    // Focus::item clips its Response.rect first; it cannot prove that the
    // original row is fully visible in both the drawer and the UI clip.
    let rect = control_rect(rows, height);
    super::quick_settings::quick_row_current(rows.ui, rect, rows.clip, rows.active)
        .then_some(rect)
}

// Adjacent Steam fields share a painted edge. Rect::contains/intersects are
// inclusive, so the seam must not belong to *both* independent contacts.
// Only restrict the logical admission geometry; the native row paint and
// its full visible focus registration remain untouched.
fn separate_mixer_contact_regions(
    gain: Option<egui::Rect>, mute: Option<egui::Rect>, ppp: f32,
) -> (Option<egui::Rect>, Option<egui::Rect>) {
    let (Some(mut g), Some(mut m)) = (gain, mute) else { return (gain, mute); };
    if !g.intersects(m) { return (gain, mute); }
    if !ppp.is_finite() || ppp <= 0.0 { return (None, None); }
    let margin = 0.5 / ppp;
    let upper_end = g.bottom();
    let lower_start = m.top();
    g.max.y = upper_end.min(lower_start - margin);
    m.min.y = lower_start.max(upper_end + margin);
    if g.intersects(m) { return (None, None); }
    (g.is_finite().then_some(g).filter(|r| r.is_positive()),
        m.is_finite().then_some(m).filter(|r| r.is_positive()))
}

/// Return from the inline mixer without reusing a tail row's hit area,
/// touch owner, or manual-scroll anchor. The opener itself is re-registered
/// by the parent; a held A or release cannot reopen it on the return paint.
pub(super) fn restore_mixer_parent(section: &mut super::SectionState, opener: Id) {
    section.focus.current = Some(opener);
    section.focus.clear_page_geometry();
    section.scroll.cancel_drawer_gesture();
    section.steam_manual_row = None;
}

/// Localized confirmed-empty roster message (Pulse succeeded and confirmed zero
/// playing applications), distinct from read-failure (`Cannot read audio output.`)
/// and generic unavailable fallback.
pub(super) fn mixer_empty_roster_note() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "No apps playing audio.",
        i18n::Lang::SimplifiedChinese => "当前没有正在播放音频的应用。",
        i18n::Lang::Russian => "Нет приложений, воспроизводящих звук.",
        i18n::Lang::French => "Aucune application ne lit de son.",
        i18n::Lang::Spanish => "Ninguna aplicación está reproduciendo audio.",
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MixerOpenerView {
    viewport: egui::ViewportId,
    pixels_per_point: u32,
    clip: egui::Rect,
    rect: egui::Rect,
    scale: u32,
    open: bool,
}

/// Complete-row and previous-frame view witness scoped exclusively to the
/// Per-app volume opener row (`Panel::show_mixer`), without modifying global Focus.
#[derive(Default)]
pub(super) struct MixerOpenerGate {
    painted: Option<(u64, MixerOpenerView)>,
    frame: Option<u64>,
    pointer_armed: Option<MixerOpenerView>,
    toggled_frame: Option<u64>,
}

impl MixerOpenerGate {
    pub(super) fn retire(&mut self) {
        self.painted = None;
        self.pointer_armed = None;
    }
}

/// Draw the Per-app volume opener row and return `true` only on a fresh,
/// independent gamepad A or pointer/touch press+release targeting a completely
/// presented row whose exact viewport/scale/clip/rect matched the prior frame.
/// When clipped (full or partial), confirm only requests reveal via `Focus::moved`.
pub(super) fn draw_mixer_opener(
    gate: &mut MixerOpenerGate,
    rows: &mut DrawerRows<'_>,
    id: Id,
    open: bool,
    eligible: bool,
    action_free: bool,
) -> bool {
    let ctx = rows.ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let label = super::t!("Per-app volume");
    let value = if open { "-" } else { super::icons::CARET_RIGHT };
    let viewport_clip = rows.clip.intersect(rows.ui.clip_rect());
    let (down, pressed, released, pointer_pos) = ctx.input(|i| {
        let p = &i.pointer;
        (p.primary_down(), p.primary_pressed(), p.primary_released(), p.interact_pos())
    });
    let pointer_owns_frame = down || pressed || released;
    let focused_before = rows.focus.current == Some(id);

    let (rect, whole, live, hit) = if super::is_steam_skin(&ctx) {
        let nominal = super::steam_qam_field_rect(rows, 48.0);
        let pane = rows.ui.max_rect();
        let rect = egui::Rect::from_min_max(
            egui::pos2(nominal.left().max(pane.left()), nominal.top()),
            egui::pos2(nominal.right().min(pane.right()), nominal.bottom()),
        );
        let whole = super::super::steam_ui::qam::rail::complete_activity_row(rect, viewport_clip).is_some();
        let live = eligible && whole && rows.active && rows.ui.is_enabled()
            && rows.ui.is_visible() && !ctx.will_discard();
        // Register the logical row even when clipped. A clipped confirm sets
        // focus.moved = true for reveal without exposing a pointer hit area.
        let hit_clip = if live { viewport_clip } else { egui::Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, hit_clip, rows.place);
        if viewport_clip.intersects(rect) {
            let palette = super::steam_skin_panels::SteamSkinPalette::steam_deck_dark();
            let painter = rows.ui.painter().with_clip_rect(viewport_clip);
            super::steam_skin_panels::paint_qam_action_row(
                &painter, rect, super::icons::SPEAKER_HIGH, label, value,
                whole && hit.focused, false, rows.s, &palette,
            );
        }
        if !whole && hit.focused {
            rows.focus.hide_ring();
        }
        (rect, whole, live, hit)
    } else {
        let h = if rows.open_style { 56.0 } else { 50.0 };
        let rect = rows.next_rect(h);
        let whole = super::super::steam_ui::qam::rail::complete_activity_row(rect, viewport_clip).is_some();
        let live = eligible && whole && rows.active && rows.ui.is_enabled()
            && rows.ui.is_visible() && !ctx.will_discard();
        let hit_clip = if live { viewport_clip } else { egui::Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, hit_clip, rows.place);
        if viewport_clip.intersects(rect) {
            let radius = if rows.open_style { 12.0 * rows.s } else { 10.0 * rows.s };
            let idle = if rows.open_style { egui::Color32::from_white_alpha(9) } else { rows.theme.surface };
            let active_bg = if rows.open_style { egui::Color32::from_white_alpha(30) } else { rows.theme.surface_hover };
            let bg = super::w::mix(idle, active_bg, if whole { hit.glow } else { 0.0 });
            rows.ui.painter().with_clip_rect(viewport_clip)
                .rect_filled(rect, super::paint::radius(radius), bg);
            if whole && hit.focused {
                rows.focus.ring_around_clipped(rect, radius, viewport_clip);
            }
            rows.button_text(rect, super::icons::SPEAKER_HIGH, label, value, rows.theme.text);
        }
        if !whole && hit.focused {
            rows.focus.hide_ring();
        }
        (rect, whole, live, hit)
    };

    let view = MixerOpenerView {
        viewport: ctx.viewport_id(),
        pixels_per_point: ctx.pixels_per_point().to_bits(),
        clip: viewport_clip,
        rect,
        scale: rows.s.to_bits(),
        open,
    };
    if gate.frame == Some(frame) {
        if !live || gate.painted.map(|(_, v)| v) != Some(view) {
            gate.retire();
        }
        return false;
    }
    gate.frame = Some(frame);
    let previous = gate.painted.take();
    if !live || !whole {
        gate.pointer_armed = None;
        return false;
    }
    let stable = previous.is_some_and(|(old_frame, old_view)| {
        old_frame.checked_add(1) == Some(frame) && old_view == view
    });
    gate.painted = Some((frame, view));
    if !stable {
        gate.pointer_armed = None;
        return false;
    }

    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
    let owns_row = hit.response.as_ref().is_some_and(|r| {
        (r.is_pointer_button_down_on() || clicked)
            && pointer_pos.is_some_and(|pos| rect.contains(pos) && viewport_clip.contains(pos))
    });
    let pointer_action = if pointer_owns_frame {
        if pressed {
            gate.pointer_armed = owns_row.then_some(view);
        }
        if released {
            gate.pointer_armed.take() == Some(view) && clicked && owns_row
        } else {
            if !down || !owns_row || gate.pointer_armed != Some(view) {
                gate.pointer_armed = None;
            }
            false
        }
    } else {
        gate.pointer_armed = None;
        false
    };
    let pad_action = !pointer_owns_frame
        && focused_before
        && hit.activated
        && rows.focus.current == Some(id);
    let toggled = action_free
        && gate.toggled_frame != Some(frame)
        && (pointer_action || pad_action);
    if toggled {
        gate.toggled_frame = Some(frame);
        gate.retire();
    }
    toggled
}

// A UI-only logical anchor for a late read-only probe. The observed app
// identity can revoke continuity, but does not confer process or write authority.
struct ReadonlyMixerFocus {
    id: Id,
    target: MixerProbeTarget,
    scope: AudioScope,
    app_identity: PulseAppIdentity,
}
impl ReadonlyMixerFocus {
    fn row_id(target: MixerProbeTarget, scope: AudioScope, identity: &PulseAppIdentity) -> Id {
        let key = format!("app-volume-probe:{:?}:{}:{}:{}:{}",
            scope, target.index, target.serial, target.sink, target.pid);
        if identity.is_empty() { qa_id(&key) }
        else { qa_id(&format!("{key}:app:{identity:?}")) }
    }

    fn same_observation(&self, latest: Publication<'_>) -> bool {
        if latest.backend != StreamBackend::ObservedPulseSinkInput || latest.owner != Some(self.scope) {
            return false;
        }
        let mut matching = latest.streams.iter()
            .filter(|s| numeric_id(&s.stream_id) == Some(self.target.index));
        let Some(stream) = matching.next() else { return false; };
        matching.next().is_none()
            && stream.stream_id == self.target.index.to_string()
            && has_label(stream) && !transient_source(stream)
            && stream.app_identity == self.app_identity
            && latest.streams.iter().filter(|s| {
                s.pulse_receipt.is_some_and(|r| r.serial == self.target.serial)
            }).count() == 1
            && stream.pulse_receipt.is_some_and(|r| {
                r.serial == self.target.serial && r.sink == self.target.sink
                    && r.process_pid == Some(self.target.pid)
            })
    }

    fn handoff(&self, binding: &Binding) -> bool {
        binding.owner == Some(self.scope)
            && binding.numeric_id == self.target.index
            && binding.receipt.serial == self.target.serial
            && binding.receipt.sink == self.target.sink
            && binding.receipt.process_pid == Some(self.target.pid)
            && binding.app_identity == self.app_identity
    }
}

fn clear_readonly_mixer_focus(rows: &mut DrawerRows<'_>, old: Id) {
    if rows.focus.current == Some(old) {
        rows.focus.current = None;
        rows.focus.take_press();
        rows.focus.set_first_page_entry(false);
        rows.focus.by_pointer = false;
    }
}

/// Rows belong to the actual sink-input, not its position or a guessed app
/// name. Retiring a row drops its Gate and revokes any queued worker lease.
#[derive(Default)]
pub(super) struct Mixer {
    rows: BTreeMap<u32, Gate>,
    track_births: TrackBirths,
    focus_hold: TrackFocusHold,
    probe_targets: Vec<MixerProbeTarget>,
    readonly_focus: Option<ReadonlyMixerFocus>,
    retired_readonly_id: Option<Id>,
    fresh_direction_all: bool,
    fresh_direction_tracks: BTreeSet<u32>,
}

fn active_tracks(latest: Publication<'_>) -> Vec<&AppAudioStream> {
    let mut result: Vec<_> = latest.streams.iter()
        .filter(|s| !transient_source(s))
        .collect();
    result.sort_by_key(|s| numeric_id(&s.stream_id));
    result
}

/// Track names are presentation-only. Check the *final* first-pass labels:
/// an application may literally be named "1/2 · Twin", colliding with the
/// ordinal added to another stream. In that case use a short, unique prefix
/// in a single namespace for every presented row (sorted by sink-input ID
/// before this call), so another literal name cannot create a third collision.
fn mixer_track_labels<'a>(tracks: &[&'a AppAudioStream]) -> Vec<std::borrow::Cow<'a, str>> {
    use std::borrow::Cow;
    let mut duplicates = BTreeMap::new();
    for &stream in tracks {
        if has_label(stream) {
            *duplicates.entry(stream.app_name.as_str()).or_insert(0_usize) += 1;
        }
    }
    let mut ordinals = BTreeMap::new();
    let mut labels: Vec<Cow<'a, str>> = tracks.iter().copied().map(|stream| {
        if !has_label(stream) {
            Cow::Borrowed(super::t!("Per-app volume"))
        } else if let Some(total) = duplicates.get(stream.app_name.as_str()).filter(|n| **n > 1) {
            let ordinal = ordinals.entry(stream.app_name.as_str()).or_insert(0_usize);
            *ordinal += 1;
            Cow::Owned(numbered_track_label(None, &stream.app_name, *ordinal, *total))
        } else {
            Cow::Borrowed(stream.app_name.as_str())
        }
    }).collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let collision = labels.iter().any(|name| !seen.insert(name.as_ref()));
    drop(seen);
    if collision {
        let total = labels.len();
        for (index, (label, &stream)) in labels.iter_mut().zip(tracks).enumerate() {
            let base = if has_label(stream) { stream.app_name.as_str() }
                else { super::t!("Per-app volume") };
            *label = Cow::Owned(numbered_track_label(None, base, index + 1, total));
        }
    }
    labels
}

impl Mixer {
    fn retire_readonly_focus(&mut self) {
        if let Some(old) = self.readonly_focus.take() {
            // The native route callback does not own the DrawerRows focus.
            // Revoke this exact UI anchor on the next draw, even if the same
            // tuple returns before the drawer observes the intermediate route.
            self.retired_readonly_id = Some(old.id);
        }
    }

    pub(super) fn retire_route_gestures(&mut self) {
        if !self.rows.is_empty() || self.focus_hold.0.is_some() || !self.fresh_direction_tracks.is_empty() {
            self.fresh_direction_all = true;
        }
        self.rows.clear();
        self.probe_targets.clear();
        self.retire_readonly_focus();
    }

    /// Retire only the affected numeric track ID without discarding unrelated
    /// live peers whose exact route and layout stayed intact.
    pub(super) fn retire_track_route(&mut self, numeric_id: u32) {
        let had_row = self.rows.remove(&numeric_id).is_some();
        let had_hold = self.focus_hold.0.as_ref().is_some_and(|h| h.numeric_id == numeric_id);
        let had_ro = self.readonly_focus.as_ref().is_some_and(|focus| focus.target.index == numeric_id);
        if had_row || had_hold || had_ro {
            self.fresh_direction_tracks.insert(numeric_id);
        }
        self.probe_targets.retain(|target| target.index != numeric_id);
        if had_ro {
            self.retire_readonly_focus();
        }
    }

    pub(super) fn reset(&mut self) {
        if !self.rows.is_empty() || self.focus_hold.0.is_some() || !self.fresh_direction_tracks.is_empty() {
            self.fresh_direction_all = true;
        }
        self.rows.clear();
        self.focus_hold = Default::default();
        self.probe_targets.clear();
        self.retire_readonly_focus();
        self.fresh_direction_tracks.clear();
    }

    pub(super) fn probe_targets(&self) -> &[MixerProbeTarget] {
        &self.probe_targets
    }

    pub(super) fn owns_receipt(&self, intent: &Intent) -> bool {
        self.rows.get(&intent.binding.numeric_id).is_some_and(|gate| gate.owns_receipt(intent))
    }

    pub(super) fn cancel_receipt_gesture(&mut self, intent: &Intent) {
        if let Some(gate) = self.rows.get_mut(&intent.binding.numeric_id) {
            gate.cancel_receipt_gesture(intent);
        }
    }

    pub(super) fn draw(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        publication: Option<Publication<'_>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        let now = Instant::now();
        self.probe_targets.clear();
        let mut prev_ro_focus = self.readonly_focus.take();
        if let Some(id) = self.retired_readonly_id.take() {
            clear_readonly_mixer_focus(rows, id);
        }
        if prev_ro_focus.as_ref().is_some_and(|old| {
            !publication.is_some_and(|latest| old.same_observation(latest))
        }) {
            if let Some(old) = prev_ro_focus.take() {
                clear_readonly_mixer_focus(rows, old.id);
                self.fresh_direction_tracks.insert(old.target.index);
            }
        }
        // Retire a selected missing/conflicting anchor before registering any
        // surviving rows. Focus::end can passively fall back to an unrelated
        // track; its next held direction is not a new gesture on that track.
        // Explicit navigation away from an old anchor is not passive fallback.
        if self.focus_hold.prepare_mixer_focus(rows.focus.current, publication, now) {
            self.fresh_direction_all = true;
        }
        let Some(latest) = publication else {
            // Temporary sample loss drops every existing writable Gate/lease.
            // HostControls::sync_audio_scope/reset already clears the hold on
            // account, game visit, drawer exit or actual loss of UI ownership.
            if !self.rows.is_empty() || self.focus_hold.0.is_some() {
                self.fresh_direction_all = true;
            }
            self.rows.clear();
            if !self.focus_hold.show_missing(rows, None, now, super::t!("Cannot read audio output.")) {
                rows.note(super::t!("Cannot read audio output."));
            }
            return None;
        };
        self.track_births.observe(latest);
        let tracks = active_tracks(latest);
        if tracks.is_empty() {
            self.rows.clear();
            let empty_note = match latest.backend {
                StreamBackend::ObservedPulseSinkInput => mixer_empty_roster_note(),
                StreamBackend::WirePlumberNode => super::t!("Cannot read audio output."),
                StreamBackend::PulseSinkInput => super::t!("Unavailable"),
            };
            if self.focus_hold.show_missing(rows, Some(latest), now, empty_note) {
                if let Some(hold) = self.focus_hold.0.as_ref() {
                    self.fresh_direction_tracks.insert(hold.numeric_id);
                }
            } else {
                rows.note(empty_note);
            }
            return None;
        }
        let mut counts = BTreeMap::new();
        for id in latest.streams.iter().filter_map(|stream| numeric_id(&stream.stream_id)) {
            *counts.entry(id).or_insert(0_usize) += 1;
        }
        let unique_id = |stream: &AppAudioStream| numeric_id(&stream.stream_id)
            .filter(|id| counts.get(id) == Some(&1) && stream.stream_id == id.to_string());
        let active_ids: BTreeSet<_> = tracks.iter().filter_map(|stream| unique_id(stream)).collect();
        for (&id, gate) in &self.rows {
            if !active_ids.contains(&id) && gate.fresh_direction_after_gap {
                self.fresh_direction_tracks.insert(id);
            }
        }
        self.rows.retain(|id, _| active_ids.contains(id));
        let labels = mixer_track_labels(&tracks);
        let ctx = rows.ui.ctx().clone();
        let viewport = rows.clip.intersect(rows.ui.clip_rect());
        let gain_height = if super::is_steam_skin(&ctx) { 64.0 } else { 80.0 };
        let fresh_direction = fresh_gain_direction(&ctx, step);
        let allow_direction = !self.fresh_direction_all || fresh_direction;
        let mut focused_probe = None;
        let mut visible_probes = Vec::new();
        let mut intent = None;
        for (index, (stream, name)) in tracks.into_iter().zip(labels).enumerate() {
            let presentation = select_stream(None, latest, stream)
                .filter(|binding| self.track_births.permits(binding));
            // When a previously focused late read-only Pulse row gains its
            // independent birth proof for the exact same stream identity, carry
            // logical focus to the newly actionable row without consuming any
            // old gesture or allowing held repeats to write on T+1.
            let mut handoff_from_readonly = false;
            if let (Some(binding), Some(old)) = (presentation.as_ref(), prev_ro_focus.as_ref())
                && rows.focus.current == Some(old.id)
                && old.handoff(binding)
            {
                rows.focus.current = Some(binding.row_id());
                handoff_from_readonly = true;
            }
            let probe_candidate = (presentation.is_none()
                && latest.backend == StreamBackend::ObservedPulseSinkInput
                && latest.owner.is_some_and(|o| o.account != 0 && o.login != 0)
                && has_label(stream))
                .then(|| {
                    let id = unique_id(stream)?;
                    let r = stream.pulse_receipt?;
                    let pid = r.process_pid.filter(|p| *p > 1)?;
                    let unique_serial = latest.streams.iter()
                        .filter(|s| s.pulse_receipt.is_some_and(|sr| sr.serial == r.serial))
                        .count() == 1;
                    (r.track_owner.is_none()
                        && r.serial != 0
                        && unique_serial
                        && r.secure_pid.is_none_or(|sp| sp == pid)
                        && (r.observed_gain || r.observed_mute.is_some()))
                        .then_some(MixerProbeTarget { index: id, serial: r.serial, sink: r.sink, pid })
                })
                .flatten();
            let row_rect = control_rect(rows, gain_height);
            if let (Some(candidate), Some(scope)) = (probe_candidate, latest.owner) {
                let ro_id = ReadonlyMixerFocus::row_id(candidate, scope, &stream.app_identity);
                if rows.active && rows.ui.is_enabled() && !ctx.will_discard()
                    && row_rect.is_positive() && row_rect.is_finite()
                {
                    // Focus-only inert placeholder (empty hit clip): lets D-pad
                    // scroll down to late unproven rows without granting pointer
                    // click, confirm, or write authority.
                    let ro_hit = rows.focus.item(rows.ui, ro_id, row_rect, egui::Rect::NOTHING, rows.place);
                    if ro_hit.focused {
                        self.readonly_focus = Some(ReadonlyMixerFocus {
                            id: ro_id, target: candidate, scope, app_identity: stream.app_identity.clone(),
                        });
                        focused_probe = Some(candidate);
                        if !viewport.contains_rect(row_rect) {
                            rows.focus.hide_ring();
                        }
                    } else if viewport.intersects(row_rect)
                        && visible_probes.len() < MAX_MULTI_PROCESSES
                        && !visible_probes.contains(&candidate)
                    {
                        visible_probes.push(candidate);
                    }
                }
            }
            // Ordinals distinguish only non-actionable drawing; they can
            // never be used as a stream identity or acquire a write lease.
            let readonly_key = format!("app-volume-readonly:{index}");
            // An invalid or duplicate ID must never inherit any persistent
            // row state. Still show the observed inventory without its input.
            let track_id = unique_id(stream);
            let mut temporary = Gate::default();
            let gate = track_id
                .map(|id| self.rows.entry(id).or_default())
                .unwrap_or(&mut temporary);
            if let Some(id) = track_id
                && (self.fresh_direction_tracks.remove(&id) || handoff_from_readonly)
            {
                gate.fresh_direction_after_gap = true;
            }
            // Retain only the selected focus metadata if this exact control
            // really registers in the current pass, even with a busy action
            // budget. Avoid cloning the full candidate for every other row.
            let mut offered_focus = TrackFocusHold::default();
            if let Some(binding) = presentation.as_ref() {
                offered_focus.remember(binding, rows.focus.current, now);
            }
            let next = gate.draw_stream(
                rows, step, stream, latest.backend, &name,
                presentation, usable, &readonly_key, pending || intent.is_some(), true,
                allow_direction,
            );
            if next.as_ref().is_some_and(|i| matches!(i.change, TrackChange::Volume(_))) && fresh_direction {
                self.fresh_direction_all = false;
            }
            if offered_focus.0.as_ref().is_some_and(|h|
                rows.focus.current == Some(h.id) && rows.focus.exists(h.id)) {
                self.focus_hold = offered_focus;
            }
            self.focus_hold.remember_gate(gate, rows.focus.current, now);
            if intent.is_none() {
                intent = next;
            }
        }
        if let Some(focused) = focused_probe {
            self.probe_targets.push(focused);
        }
        for candidate in visible_probes {
            if self.probe_targets.len() >= MAX_MULTI_PROCESSES {
                break;
            }
            if !self.probe_targets.contains(&candidate) {
                self.probe_targets.push(candidate);
            }
        }
        if self.focus_hold.show_missing(rows, Some(latest), now, super::t!("Unavailable"))
            && let Some(hold) = self.focus_hold.0.as_ref()
        {
            self.fresh_direction_tracks.insert(hold.numeric_id);
        }
        intent
    }
}

#[cfg(test)]
mod tests {
use crate::test_textures::FrameTextures;
    use egui::{Event, Modifiers, PointerButton, Pos2, Rangef, Rect, vec2};
    use ui::{Theme, icons};

    use super::super::super::focus::{Focus, Place};
    use super::super::{DrawerRows, Step, level};
    use super::*;

    pub(super) fn stream(id: &str, name: &str, app_id: Option<AppId>, volume: u8) -> AppAudioStream {
        AppAudioStream {
            stream_id: id.to_owned(),
            app_identity: Default::default(),
            app_name: name.to_owned(),
            binary_name: format!("{name}-bin"),
            app_id,
            secure_pid: None,
            pulse_receipt: Some(PulseStreamReceipt {
                track_owner: None, process_pid: None, secure_pid: None, observed_gain: true, observed_mute: None,
                sink: 7,
                serial: 300 + id.parse::<u64>().unwrap(),
                game: app_id,
            }),
            volume_pct: volume,
            muted: false,
        }
    }

    pub(super) fn pulse(streams: &[AppAudioStream]) -> Publication<'_> {
        Publication {
            owner: None,
            backend: StreamBackend::PulseSinkInput,
            streams,
        }
    }

    fn old_selector(playing: AppId, streams: &[AppAudioStream]) -> Option<&AppAudioStream> {
        streams
            .iter()
            .find(|s| s.app_id == Some(playing))
            .or_else(|| streams.first())
    }

    fn slider(
        ctx: &egui::Context,
        textures: &mut FrameTextures,
        focus: &mut Focus,
        key: &str,
        current: u8,
        delta: i32,
        events: Vec<Event>,
    ) -> (Option<u8>, bool) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let mut result = None;
        let mut output = ctx
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    if result.is_some() {
                        return;
                    }
                    let previous = focus.current;
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows {
                        ui,
                        theme: &theme,
                        focus,
                        clip: screen,
                        span: Rangef::new(160.0, 620.0),
                        y: 90.0,
                        s: 1.0,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    let result_level = level(
                        &mut rows,
                        Step {
                            item: previous,
                            delta,
                        },
                        key,
                        icons::SPEAKER_HIGH,
                        "Per-app volume fixture",
                        Some(current),
                        0,
                        true,
                    );
                    let captures = ctx.read_response(qa_id(key)).is_some_and(|response| {
                        response.clicked() || response.is_pointer_button_down_on()
                    });
                    result = Some((result_level, captures));
                },
            );
        textures.finish(&mut output);
        result.expect("real QAM slider")
    }

    fn pointer(pressed: bool) -> Vec<Event> {
        let pos = Pos2::new(538.0, 135.0);
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    fn draw(
        ctx: &egui::Context,
        textures: &mut FrameTextures,
        focus: &mut Focus,
        gate: &mut Gate,
        playing: Option<AppId>,
        latest: Publication<'_>,
        delta: i32,
        events: Vec<Event>,
    ) -> Option<Intent> {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let mut result = None;
        let mut output = ctx
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let previous = focus.current;
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows {
                        ui,
                        theme: &theme,
                        focus,
                        clip: screen,
                        span: Rangef::new(160.0, 620.0),
                        y: 90.0,
                        s: 1.0,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    let candidate = gate.draw(
                        &mut rows,
                        Step {
                            item: previous,
                            delta,
                        },
                        playing,
                        Some(latest),
                        true,
                        false,
                    );
                    if candidate.is_some() {
                        assert!(result.is_none(), "more than one intent in a real frame");
                        result = candidate;
                    }
                },
            );
        textures.finish(&mut output);
        result
    }

    #[test]
    fn only_live_game_streams_can_be_volume_targets() {
        let mut effect = stream("43", "pw-play", Some(42), 100);
        assert!(display(Some(42), pulse(std::slice::from_ref(&effect))).is_none());
        effect.app_name = "UI sound".into();
        effect.binary_name = "/usr/bin/pw-play".into();
        let game = stream("44", "Game", Some(42), 35);
        let contenders = [effect.clone(), game.clone()];
        assert!(display(None, pulse(&contenders)).is_none());
        assert!(display(Some(0), pulse(&contenders)).is_none());
        assert!(display(Some(7), pulse(&contenders)).is_none());
        // A transient row with the same game property is ambiguous even if
        // its label is excluded: the game shortcut may not guess ownership.
        assert!(display(Some(42), pulse(&contenders)).is_none());
        assert!(select(Some(42), pulse(&contenders)).is_none());
        assert!(select_stream(None, pulse(&contenders), &contenders[0]).is_none());
        assert_eq!(select_stream(None, pulse(&contenders), &contenders[1]).unwrap().numeric_id, 44);

        // An unrelated UI stream is not a competing game receipt. Bind both
        // the displayed app and the exact parsed receipt to that distinction.
        let mut unrelated = stream("43", "UI sound", None, 100);
        unrelated.binary_name = "/usr/bin/pw-play".into();
        let streams = [unrelated, game];
        assert_eq!(display(Some(42), pulse(&streams)).unwrap().stream_id, "44");
        assert_eq!(select(Some(42), pulse(&streams)).unwrap().numeric_id, 44);
        assert!(select(Some(7), pulse(&streams)).is_none());
        assert!(select_stream(None, pulse(&streams), &streams[0]).is_none());
    }

    #[test]
    fn qam_per_app_volume_old_level_sends_game_pad_or_release_to_the_other_stream() {
        let playing = [stream("41", "Synthetic game", Some(42), 26)];
        let replacement = [stream("88", "Synthetic chat", None, 47)];
        let key = "app-volume";
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        focus.current = Some(qa_id(key));
        let original = old_selector(42, &playing).unwrap();
        assert_eq!(original.stream_id, "41");
        slider(&ctx, &mut textures, &mut focus, key, original.volume_pct, 0, vec![]);
        let chosen = old_selector(42, &replacement).unwrap();
        let pad = slider(&ctx, &mut textures, &mut focus, key, chosen.volume_pct, 1, vec![]).0;
        assert_eq!(
            pad.map(|pct| (chosen.stream_id.as_str(), pct)),
            Some(("88", 52))
        );

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        slider(&ctx, &mut textures, &mut focus, key, original.volume_pct, 0, vec![]);
        let (_, held) = slider(&ctx, &mut textures, &mut focus, key, original.volume_pct, 0, pointer(true));
        assert!(held, "real original row owns the press");
        let (pct, clicked) = slider(&ctx, &mut textures, &mut focus, key, chosen.volume_pct, 0, pointer(false));
        assert!(clicked, "same old widget ID treats release as its click");
        assert_eq!(pct.map(|_| chosen.stream_id.as_str()), Some("88"));

        focus.current = Some(qa_id("volume"));
        assert_eq!(
            slider(&ctx, &mut textures, &mut focus, "volume", 33, 1, vec![]).0,
            Some(38)
        );
    }

    #[test]
    fn qam_per_app_volume_real_draw_does_not_retarget_old_pad_or_pointer() {
        let playing = [stream("41", "Game A", Some(42), 26)];
        let game_b = [stream("41", "Game B", Some(77), 47)];
        let chat = [stream("88", "Synthetic Chat", None, 47)];
        let a = select(Some(42), pulse(&playing)).unwrap();
        let b = select(Some(77), pulse(&game_b)).unwrap();
        assert_ne!(a.row_id(), b.row_id());
        let mut gate = Gate::default();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        focus.current = Some(a.row_id());
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&playing),
                0,
                vec![]
            )
            .is_none()
        );
        let own = draw(
            &ctx,
            &mut textures,
            &mut focus,
            &mut gate,
            Some(42),
            pulse(&playing),
            1,
            vec![],
        )
        .unwrap();
        assert_eq!(own.authorize(pulse(&playing)), Some(("41", TrackChange::Volume(31))));
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(77),
                pulse(&game_b),
                1,
                vec![]
            )
            .is_none()
        );
        assert!(
            own.authorize(pulse(&playing)).is_none(),
            "old token revoked even with original stream unchanged"
        );
        focus.current = Some(b.row_id());
        assert_eq!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(77),
                pulse(&game_b),
                1,
                vec![]
            )
            .unwrap()
            .authorize(pulse(&game_b)),
            Some(("41", TrackChange::Volume(52)))
        );

        let mut gate = Gate::default();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&playing),
                0,
                vec![]
            )
            .is_none()
        );
        let press = draw(
            &ctx,
            &mut textures,
            &mut focus,
            &mut gate,
            Some(42),
            pulse(&playing),
            0,
            pointer(true),
        )
        .unwrap();
        assert_eq!(
            press.authorize(pulse(&playing)).map(|(id, _)| id),
            Some("41")
        );
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&chat),
                0,
                vec![]
            )
            .is_none()
        );
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                None,
                pulse(&chat),
                1,
                pointer(false)
            )
            .is_none()
        );
        assert!(press.authorize(pulse(&playing)).is_none());
        // An idle desktop never offers an actionable game-volume binding.
        assert!(select(None, pulse(&chat)).is_none());
    }

    #[test]
    fn w39_mixer_receipt_cannot_follow_same_label_recycled_input_or_returned_visit() {
        fn view(binding: Binding) -> (Gate, Intent) {
            let visit = Arc::new(AtomicBool::new(true));
            let gain = Arc::new(AtomicBool::new(true));
            let mut gate = Gate::default();
            gate.displayed = Some(binding.clone());
            gate.visit = Some(Arc::clone(&visit));
            gate.gain_visible = Some(Arc::clone(&gain));
            (gate, Intent { binding, visit, gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: Some(gain),
                change: TrackChange::Volume(51) })
        }

        let tracks = [stream("41", "Same app", Some(42), 26), stream("44", "Same app", Some(42), 47)];
        let latest = pulse(&tracks);
        let media = select_stream(None, latest, &tracks[0]).unwrap();
        let voice = select_stream(None, latest, &tracks[1]).unwrap();
        let (media_gate, old) = view(media.clone());
        let (voice_gate, voice_intent) = view(voice);
        let mut mixer = Mixer::default();
        mixer.rows.insert(41, media_gate);
        mixer.rows.insert(44, voice_gate);
        assert!(mixer.owns_receipt(&old));
        assert!(mixer.owns_receipt(&voice_intent));
        assert_eq!(old.authorize(latest), Some(("41", TrackChange::Volume(51))));
        assert_eq!(voice_intent.authorize(latest), Some(("44", TrackChange::Volume(51))));

        // Node number, display name and AppId are all reused, but not serial.
        let mut recycled = tracks.clone();
        recycled[0].pulse_receipt.as_mut().unwrap().serial += 1;
        let fresh = pulse(&recycled);
        let replacement = select_stream(None, fresh, &recycled[0]).unwrap();
        let (new_gate, new) = view(replacement);
        mixer.rows.insert(41, new_gate);
        assert!(!mixer.owns_receipt(&old));
        assert!(old.authorize(fresh).is_none());
        assert!(mixer.owns_receipt(&new) && mixer.owns_receipt(&voice_intent));

        // Even the exactly matching track returning after a visit cannot
        // recover the old receipt or the old sightline's queued command.
        let (returned_gate, returned) = view(media);
        mixer.rows.insert(41, returned_gate);
        assert!(!mixer.owns_receipt(&old) && !mixer.owns_receipt(&new));
        assert!(mixer.owns_receipt(&returned) && mixer.owns_receipt(&voice_intent));
        mixer.reset();
        assert!(!mixer.owns_receipt(&returned) && !mixer.owns_receipt(&voice_intent));
    }

    #[test]
    fn w39_failed_receipt_abandons_held_drag_but_allows_a_fresh_gesture() {
        let tracks = [stream("41", "Fixture", Some(42), 26)];
        let latest = pulse(&tracks);
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, vec![]).is_none());
        let sent = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, pointer(true))
            .expect("starting gesture reaches the exact visible stream");
        assert!(gate.owns_receipt(&sent));
        gate.cancel_receipt_gesture(&sent);
        assert!(gate.owns_receipt(&sent), "failure remains attributable to current row");
        // Still going through the live draw path and a held pointer, not a
        // fabricated provider completion or a real volume command.
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0,
            vec![Event::PointerMoved(Pos2::new(570.0, 135.0))]).is_none());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, pointer(false)).is_none());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, pointer(true))
            .is_some_and(|new| new.authorize(latest).is_some_and(|(id, _)| id == "41")));
    }

    #[test]
    fn m48b_failed_game_gain_requires_fresh_direction_without_erasing_current_error() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let rows = w33_observed(&w37_secure_game_track(41, 74, 19, 38));
        let latest = w37_live_game(&rows);
        let id = select(Some(42), latest).unwrap().row_id();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        let key = |repeat| fixture_direction_key_edge(egui::Key::ArrowRight, repeat);
        focus.current = Some(id);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, vec![]).is_none());
        let sent = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 1, key(false))
            .expect("initial directed gain intent");
        assert_eq!(sent.authorize(latest), Some(("41", TrackChange::Volume(43))));
        let visit = Arc::new(AtomicBool::new(true));
        let now = Instant::now();
        let owner = latest.owner.unwrap();
        let note = MixerTerminalNote::new(owner, visit.clone(), 3, 9, sent.note_identity(),
            MixerTerminalKind::Unconfirmed, now).unwrap();
        assert!(gate.owns_receipt(&sent));
        gate.cancel_receipt_gesture(&sent);
        assert!(gate.owns_receipt(&sent), "current failed receipt still owns the error");
        assert!(gate.fresh_direction_after_gap, "failed directional gain must retire the held direction");

        // A host draw clears its terminal note whenever another intent is
        // emitted. An unchanged readback and stale success must not cause a
        // repeat write or erase this newer failure.
        for (delta, events) in [(1, key(true)), (0, vec![]), (1, key(true)), (1, vec![])] {
            assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, delta, events).is_none(),
                "held repeat is not a new retry");
            assert_eq!(focus.current, Some(id));
            assert!(note.valid(Some(owner), Some(&visit), 3, Some(8), Some(latest), now));
            assert!(gate.owns_receipt(&sent));
        }
        let fresh = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 1, key(false))
            .expect("new physical direction permits retry");
        assert_eq!(fresh.authorize(latest), Some(("41", TrackChange::Volume(43))));
        assert!(!gate.fresh_direction_after_gap);

        // A successor stream is not the earlier request's source, even
        // though the displayed game and process remain the same.
        let replacement = w33_observed(&w37_secure_game_track(42, 75, 19, 53));
        let returned = w37_live_game(&replacement);
        assert!(fresh.authorize(returned).is_none());
        assert!(!note.valid(Some(owner), Some(&visit), 3, Some(8), Some(returned), now));
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), returned, 1, key(true)).is_none());
        assert!(!gate.owns_receipt(&sent));
    }

    #[test]
    fn w39_reflow_or_clipped_controls_cannot_consume_a_held_old_audio_gesture() {
        let tracks = [stream("41", "Fixture", Some(42), 26)];
        let latest = pulse(&tracks);
        let binding = select(Some(42), latest).unwrap();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let mut frame = |y: f32, height: f32, delta: i32, events: Vec<Event>| {
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                focus.current = Some(binding.row_id());
                focus.begin(ui, None, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus,
                    clip: Rect::from_min_max(screen.min, Pos2::new(800.0, height)),
                    span: Rangef::new(160.0, 620.0), y, s: 1.25,
                    active: true, place: Place::Page, open_style: true };
                result = gate.draw(&mut rows, Step { item: Some(binding.row_id()), delta },
                    Some(42), Some(latest), true, false);
                rows.focus.end(&[binding.row_id()], binding.row_id());
            });
            textures.finish(&mut output);
            result
        };
        assert!(frame(90.0, 600.0, 0, vec![]).is_none());
        let sent = frame(90.0, 600.0, 0, pointer(true)).expect("visible gesture");
        // Pointer remains physically inside both positions, but the change
        // in row placement invalidates the previously captured gesture.
        assert!(frame(100.0, 600.0, 0, vec![Event::PointerMoved(Pos2::new(557.0, 135.0))]).is_none());
        assert!(sent.authorize(latest).is_none(),"reflow retires the queued old contact, not only its next move");
        assert!(frame(100.0, 600.0, 0, pointer(false)).is_none());
        // A partially visible rect still reaches Focus::item but cannot
        // produce either a controller write or an attributed receipt.
        assert!(frame(100.0, 146.0, 1, vec![]).is_none());
        assert!(sent.authorize(latest).is_none());
        assert!(frame(100.0, 600.0, 0, vec![]).is_none());
        assert_eq!(frame(100.0, 600.0, 1, vec![]).unwrap().authorize(latest),
            Some(("41", TrackChange::Volume(31))));
    }

    #[test]
    fn w44_qam_long_duplicate_track_keeps_its_number_before_elision() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let mut focus = Focus::default();
        let long = "Shared application prefix ".repeat(9);
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            for s in [1.0, 1.25, 1.50] {
                let rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(160.0, 460.0), y: 90.0, s,
                    active: true, place: Place::Page, open_style: true,
                };
                for role in [None, Some("Per-app volume")] {
                    let first = numbered_track_label(role, &long, 1, 2);
                    let second = numbered_track_label(role, &long, 2, 2);
                    assert!(first.starts_with("1/2 ") && second.starts_with("2/2 "));
                    assert!(first.ends_with(&long) && second.ends_with(&long));
                    for steam_skin in [false, true] {
                        assert!(track_label_overflows(&rows, &first, steam_skin));
                        assert!(track_label_overflows(&rows, &second, steam_skin));
                        assert!(!track_label_overflows(&rows, "Mix", steam_skin));
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w44_qam_resize_preserves_track_focus_but_needs_a_fresh_step() {
        let tracks = [stream("41", "Fixture", Some(42), 26)];
        let latest = pulse(&tracks);
        let selected = select(Some(42), latest).unwrap().row_id();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        focus.current = Some(selected);
        let theme = Theme::default();
        let mut gate = Gate::default();
        let mut frame = |width: f32, s: f32, delta: i32| {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 600.0));
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(100.0, width - 60.0), y: 90.0, s,
                    active: true, place: Place::Page, open_style: true,
                };
                result = gate.draw(&mut rows, Step { item: Some(selected), delta },
                    Some(42), Some(latest), true, false);
                assert_eq!(rows.focus.current, Some(selected));
            });
            textures.finish(&mut output);
            result
        };
        assert!(frame(800.0, 1.0, 0).is_none());
        let old = frame(800.0, 1.0, 1).expect("same visible track");
        assert!(old.authorize(latest).is_some());
        assert!(frame(640.0, 1.5, 1).is_none(), "old step is not a new-surface input");
        assert!(old.authorize(latest).is_none());
        assert_eq!(frame(640.0, 1.5, 1).unwrap().authorize(latest),
            Some(("41", TrackChange::Volume(31))));
    }

    #[test]
    fn w34_multiple_playback_retires_held_dedicated_track_even_if_steam_stream_is_unchanged() {
        let playing = [stream("41", "Synthetic game A", Some(42), 26)];
        let latest = pulse(&playing);
        let binding = select(Some(42), latest).unwrap();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        focus.current = Some(binding.row_id());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, vec![]).is_none());
        let pressed = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, pointer(true))
            .expect("fresh press on the exclusive Steam track");
        assert_eq!(pressed.authorize(latest).map(|(id, _)| id), Some("41"));
        assert!(gate.pointer_owner && pressed.active());

        // B joins while the old pointer is held. The dedicated adapter paints
        // the unavailable row, regardless of A's unchanged audio publication.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            focus.begin(ui, None, false);
            let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                span: Rangef::new(160.0, 620.0), y: 90.0, s: 1.0,
                active: true, place: Place::Page, open_style: true };
            gate.draw_ambiguous_game(&mut rows, Step { item: Some(binding.row_id()), delta: 1 });
            assert!(rows.y > 90.0, "the read-only row is still laid out");
        });
        textures.finish(&mut output);
        assert_eq!(gate.current_track(), None);
        assert!(!gate.pointer_owner && !pressed.active());
        assert!(pressed.authorize(latest).is_none(), "old queued intent is revoked");
        assert!(!execute_pulse(&pressed, 100, || true, |_, _| panic!("retired intent reached the provider")));
        // The independent exact mixer row still has authority to this same
        // observation. No change in owner scope or mixer selector is needed.
        assert!(select_stream(None, latest, &playing[0]).is_some());

        // Even if B disappears before the button is released, that release
        // belongs to the retired A visit, not a newly presented slider.
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, pointer(false)).is_none());
        focus.current = Some(binding.row_id());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 1, vec![]).is_none(),
            "held repeat after ambiguous bounce must not write without a fresh direction edge");
        let fresh_right = vec![Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }];
        let fresh = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 1, fresh_right)
            .expect("new directed gesture on the uniquely running game");
        assert_eq!(fresh.authorize(latest), Some(("41", TrackChange::Volume(31))));
        assert!(pressed.authorize(latest).is_none(), "new visit cannot revive prior intent");
    }

    #[test]
    fn w52_qam_game_gain_stationary_hold_and_release_do_not_replay() {
        let stream = stream("41", "Synthetic game", Some(42), 26);
        let original = [stream.clone()];
        let changed = [AppAudioStream { volume_pct: 18, ..stream }];
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        let mut frame = |streams: &[AppAudioStream], events| {
            draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), pulse(streams), 0, events)
        };

        assert!(frame(&original, vec![]).is_none());
        let first = frame(&original, pointer(true)).expect("fresh press writes immediately");
        assert_eq!(first.authorize(pulse(&original)).map(|(id, _)| id), Some("41"));
        assert!(frame(&changed, vec![]).is_none(), "readback is not pointer motion");
        let moved = Pos2::new(570.0, 135.0);
        let second = frame(&changed, vec![Event::PointerMoved(moved)])
            .expect("moving the captured pointer writes again");
        assert_eq!(second.authorize(pulse(&changed)).map(|(id, _)| id), Some("41"));
        assert!(frame(&changed, vec![Event::PointerButton {
            pos: moved, button: PointerButton::Primary, pressed: false,
            modifiers: Modifiers::NONE,
        }]).is_none(), "release at the same position must not rewrite");
    }

    #[test]
    fn qam_per_app_volume_real_draw_rejects_drag_that_started_off_the_row() {
        let desktop = [stream("88", "Synthetic app", Some(42), 33)];
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        let outside = Pos2::new(100.0, 30.0);
        let inside = Pos2::new(538.0, 135.0);
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                0,
                vec![]
            )
            .is_none()
        );
        let events = vec![
            Event::PointerMoved(outside),
            Event::PointerButton {
                pos: outside,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ];
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                0,
                events
            )
            .is_none()
        );
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                1,
                vec![Event::PointerMoved(inside)]
            )
            .is_none()
        );
        assert!(
            draw(
                &ctx,
                &mut textures,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                1,
                pointer(false)
            )
            .is_none()
        );
    }

    fn fixture_gain(value: u8) -> u32 {
        u32::from(value) * 65536 / 100
    }

    fn replace_fixture_gain(raw: &str, value: u8) -> String {
        raw.replace("17039 / 26%", &format!("{} / {value}%", fixture_gain(value)))
    }

    fn raw(id: &str, sink: u32, serial: u64, game: Option<u32>, name: &str) -> String {
        let game_prop = game.map_or(String::new(), |id| format!("\t\tsteam.app_id = \"{id}\"\n"));
        format!(
            "Sink Input #{id}\n\tSink: {sink}\n\tVolume: mono: 17039 / 26% / 0.00 dB\n\tProperties:\n\t\tapplication.name = \"{name}\"\n\t\tapplication.process.binary = \"binary\"\n\t\tobject.serial = \"{serial}\"\n{game_prop}\n"
        )
    }

    #[test]
    fn w09_qam_game_volume_requires_an_observed_sample_and_uncontested_owner() {
        let one = replace_fixture_gain(&raw("41", 7, 341, Some(42), "Game"), 100);
        let valid = parse_observed_pulse_streams(&one);
        let publish = |streams| Publication { owner: None, backend: StreamBackend::ObservedPulseSinkInput, streams };
        assert_eq!(display(Some(42), publish(&valid)).unwrap().volume_pct, 100);
        assert!(display(None, publish(&valid)).is_none());
        assert!(select(Some(42), publish(&valid)).is_some());
        let missing = one.replace("100%", "unknown");
        assert_eq!(parse_pactl_list_sink_inputs(&missing)[0].volume_pct, 100);
        let missing_rows = parse_observed_pulse_streams(&missing);
        assert!(!missing_rows.is_empty());
        assert!(select(Some(42), publish(&missing_rows)).is_none());
        let duplicate = one.replace("\tProperties:", "\tVolume: front-left: 2000 / 3%\n\tProperties:");
        let duplicate_rows = parse_observed_pulse_streams(&duplicate);
        assert!(select(Some(42), publish(&duplicate_rows)).is_none());
        let both = one + raw("42", 7, 342, Some(42), "Unknown App").as_str();
        let both = parse_observed_pulse_streams(&both);
        assert_eq!(both.len(), 2);
        assert!(select(Some(42), publish(&both)).is_none());
    }

    #[test]
    fn w10_k7_mixer_lists_later_tracks_and_unknown_does_not_poison_other_receipts() {
        let known: String = (1..=6).map(|id|
            raw(&id.to_string(), 7, 340+id, None, &format!("App {id}"))
        ).collect();
        let missing = raw("7", 7, 347, None, "Unreadable").replace("26%", "unknown");
        let alternate = replace_fixture_gain(&raw("8", 7, 348, None, "Real 100"), 100);
        let streams = parse_observed_pulse_streams(&format!("{known}{missing}{alternate}"));
        let publication = pulse(&streams);
        let tracks = active_tracks(publication);
        assert_eq!(tracks.len(), 8);
        assert_eq!(tracks[4].stream_id, "5");
        assert_eq!(tracks[6].observed_pulse_volume(), None);
        assert_eq!(tracks[7].observed_pulse_volume(), Some(100));
        assert!(select_stream(None, publication, tracks[6]).is_none());
        let selected = select_stream(None, publication, tracks[4]).unwrap();
        assert_eq!(selected.numeric_id, 5);
        assert!(selected.verified_stream(publication).is_some());

        let collision = missing.replace("object.serial = \"347\"", "object.serial = \"345\"");
        let duplicate = parse_observed_pulse_streams(&format!("{known}{collision}"));
        assert!(selected.verified_stream(pulse(&duplicate)).is_none());
    }

    #[test]
    fn w10_k7_mixer_worker_rejects_recycled_row_and_checks_real_readback() {
        let first = raw("5", 7, 345, None, "Fixture");
        let snapshot = parse_observed_pulse_streams(&first);
        let b = select_stream(None, pulse(&snapshot), &snapshot[0]).unwrap();
        let mut gate = Gate::default();
        let focused = Gesture::Pad { previous: Some(b.row_id()), current: Some(b.row_id()) };
        assert!(gate.reduce(1, Some(&b), focused, false, Some(65)).is_none());
        let intent = gate.reduce(2, Some(&b), focused, false, Some(65)).unwrap();
        let replaced = raw("5", 7, 440, None, "Fixture");
        let mut reads = 0;
        assert!(!execute_pulse(&intent, 80, || true, |tool, args| {
            assert_eq!((tool, args), ("pactl", ["list", "sink-inputs"].as_slice()));
            reads += 1;
            Some(replaced.clone())
        }));
        assert_eq!(reads, 1);

        let mut writes = 0;
        assert!(!execute_pulse(&intent, 80, || true, |tool, args| {
            assert_eq!(tool, "pactl");
            if args == ["list", "sink-inputs"] {
                // The server accepted the action but did not apply the level.
                Some(first.clone())
            } else {
                assert_eq!(args, ["set-sink-input-volume", "5", "42598"]);
                writes += 1;
                Some(String::new())
            }
        }));
        assert_eq!(writes, 1);
        assert!(execute_pulse(&intent, 80, || true, |tool, args| {
            assert_eq!(tool, "pactl");
            if args == ["list", "sink-inputs"] {
                Some(if writes == 1 { first.clone() } else { replace_fixture_gain(&first, 65) })
            } else {
                assert_eq!(args, ["set-sink-input-volume", "5", "42598"]);
                writes += 1;
                Some(String::new())
            }
        }));
        assert_eq!(writes, 2);
        gate.reset();
        assert!(!execute_pulse(&intent, 80, || true, |_, _| panic!("retired row issued a command")));
    }

    #[test]
    fn qam_per_app_volume_authorization_distinguishes_real_pulse_receipts_and_ambiguous_names() {
        let first = raw("41", 7, 341, Some(42), "Game");
        let stable = parse_pactl_list_sink_inputs(&first);
        let target = select(Some(42), pulse(&stable)).unwrap();
        let keyboard = Gesture::Pad {
            previous: Some(target.row_id()),
            current: Some(target.row_id()),
        };
        let mut gate = Gate::default();
        assert!(
            gate.reduce(1, Some(&target), keyboard, false, Some(32))
                .is_none()
        );
        assert!(
            gate.reduce(2, Some(&target), keyboard, true, Some(32))
                .is_none()
        );
        let intent = gate
            .reduce(3, Some(&target), keyboard, false, Some(32))
            .unwrap();
        assert!(
            gate.reduce(3, Some(&target), keyboard, false, Some(32))
                .is_none()
        );
        assert_eq!(intent.authorize(pulse(&stable)), Some(("41", TrackChange::Volume(32))));
        assert!(
            intent
                .authorize(Publication {
                    owner: None,
                    backend: StreamBackend::WirePlumberNode,
                    streams: &stable
                })
                .is_none()
        );
        let name_hint_only = raw("41", 7, 341, None, "steam_app_42");
        assert_eq!(
            parse_pactl_list_sink_inputs(&name_hint_only)[0].app_id,
            Some(42)
        );
        for changed in [
            String::new(),
            raw("41", 8, 341, Some(42), "Game"),
            raw("41", 7, 444, Some(42), "Game"),
            raw("41", 7, 341, Some(77), "Another app"),
            first.replace("\t\tobject.serial = \"341\"\n", ""),
            first.replace(
                "object.serial = \"341\"",
                "object.serial = \"341\"\n\t\tobject.serial = \"342\"",
            ),
            first.replace(
                "steam.app_id = \"42\"",
                "steam.app_id = \"42\"\n\t\tSteamAppId = \"77\"",
            ),
            format!(
                "{first}{}",
                raw("44", 7, 444, Some(42), "Second game stream")
            ),
            format!(
                "{first}{}",
                raw("041", 7, 444, Some(77), "Duplicate number")
            ),
            format!("{first}{}", raw("44", 7, 341, Some(77), "Duplicate serial")),
            name_hint_only,
        ] {
            let latest = parse_pactl_list_sink_inputs(&changed);
            assert!(intent.authorize(pulse(&latest)).is_none(), "{changed}");
        }
        // A changed publication in a second egui pass of this very frame
        // revokes the accepted intent rather than retargeting the old step.
        let moved = parse_pactl_list_sink_inputs(&raw("41", 8, 341, Some(42), "Game"));
        let replacement = select(Some(42), pulse(&moved)).unwrap();
        assert!(
            gate.reduce(3, Some(&replacement), keyboard, false, Some(36))
                .is_none()
        );
        assert!(intent.authorize(pulse(&stable)).is_none());
    }

    #[test]
    fn w53_mixer_target_visit_survives_pointer_cleanup_but_not_a_stream_replacement() {
        let original = parse_pactl_list_sink_inputs(&raw("41", 7, 341, Some(42), "Game"));
        let replaced = parse_pactl_list_sink_inputs(&raw("41", 7, 342, Some(42), "Game"));
        let shown = select(Some(42), pulse(&original)).unwrap();
        let replacement = select(Some(42), pulse(&replaced)).unwrap();
        let pad = |binding: &Binding| Gesture::Pad {
            previous: Some(binding.row_id()),
            current: Some(binding.row_id()),
        };
        let press = Gesture::Pointer {
            pressed: true,
            down: true,
            released: false,
            captured: true,
        };
        let release = Gesture::Pointer {
            pressed: false,
            down: false,
            released: true,
            captured: true,
        };
        let mut gate = Gate::default();
        assert!(gate.reduce(1, Some(&shown), pad(&shown), false, Some(20)).is_none());
        let drag = gate.reduce(2, Some(&shown), press, false, Some(55)).unwrap();
        assert!(gate.pointer_owner);
        let pad_step = gate.reduce(3, Some(&shown), pad(&shown), false, Some(60)).unwrap();
        assert!(!gate.pointer_owner);
        assert!(Arc::ptr_eq(&drag.visit, &pad_step.visit));
        assert_eq!(pad_step.authorize(pulse(&original)), Some(("41", TrackChange::Volume(60))));
        assert!(gate.reduce(4, Some(&shown), release, false, Some(5)).is_none());

        gate.reduce(5, Some(&shown), press, false, Some(62)).unwrap();
        let released = gate.reduce(6, Some(&shown), release, false, Some(64)).unwrap();
        assert!(Arc::ptr_eq(&drag.visit, &released.visit));
        assert!(!gate.pointer_owner);
        assert_eq!(released.authorize(pulse(&original)), Some(("41", TrackChange::Volume(64))));
        assert!(gate.reduce(7, Some(&shown), release, false, Some(5)).is_none());

        // Numeric stream ID and game remain the same, but the old visit and
        // its queued write must not follow a replacement stream instance.
        assert!(released.authorize(pulse(&replaced)).is_none());
        assert!(gate.reduce(8, Some(&replacement), release, false, Some(5)).is_none());
        assert!(!released.active());
        let fresh = gate
            .reduce(9, Some(&replacement), pad(&replacement), false, Some(65))
            .unwrap();
        assert!(!Arc::ptr_eq(&released.visit, &fresh.visit));
        assert!(fresh.authorize(pulse(&original)).is_none());
        assert_eq!(fresh.authorize(pulse(&replaced)), Some(("41", TrackChange::Volume(65))));
    }

    #[test]
    fn qam_per_app_volume_worker_checks_current_identity_and_never_crosses_backends() {
        use std::cell::Cell;
        let first = raw("41", 7, 341, Some(42), "Game");
        let streams = parse_pactl_list_sink_inputs(&first);
        let binding = select(Some(42), pulse(&streams)).unwrap();
        let status = Gesture::Pad {
            previous: Some(binding.row_id()),
            current: Some(binding.row_id()),
        };
        let mut gate = Gate::default();
        gate.reduce(1, Some(&binding), status, false, None);
        let intent = gate
            .reduce(2, Some(&binding), status, false, Some(80))
            .unwrap();
        for (read, live_after_read, respond, expected_writes, expected_success) in [
            (Some(first.clone()), true, true, 1, true),
            (Some(first.clone()), true, false, 1, false),
            (Some(first.clone()), false, true, 0, false),
            (
                Some(raw("41", 8, 341, Some(42), "Game")),
                true,
                true,
                0,
                false,
            ),
            (
                Some(raw("41", 7, 443, Some(42), "Game")),
                true,
                true,
                0,
                false,
            ),
            (
                Some(raw("41", 7, 341, Some(77), "Other app")),
                true,
                true,
                0,
                false,
            ),
            (None, true, true, 0, false),
        ] {
            let live = Cell::new(true);
            let mut calls = Vec::new();
            let good = execute_pulse(
                &intent,
                60,
                || live.get(),
                |command, args| {
                    calls.push(format!("{command} {}", args.join(" ")));
                    if args == ["list", "sink-inputs"] {
                        live.set(live_after_read);
                        if calls.len() > 1 { read.as_ref().map(|s| replace_fixture_gain(s, 60)) } else { read.clone() }
                    } else {
                        assert_eq!(command, "pactl");
                        assert_eq!(args, ["set-sink-input-volume", "41", "39321"]);
                        respond.then(String::new)
                    }
                },
            );
            assert_eq!(good, expected_success);
            assert_eq!(calls[0], "pactl list sink-inputs");
            assert_eq!(calls.len(), 1 + expected_writes + usize::from(expected_success), "{calls:?}");
        }

        // A final read can outlive the worker deadline without changing the
        // focused game. Its apparently matching levels are not a fresh receipt.
        let still_fresh = Cell::new(true);
        let mut reads = 0;
        assert!(!execute_pulse(&intent, 60, || still_fresh.get(), |cmd, args| {
            assert_eq!(cmd, "pactl");
            if args == ["list", "sink-inputs"] {
                reads += 1;
                if reads == 2 { still_fresh.set(false); }
                Some(replace_fixture_gain(&first, 60))
            } else {
                assert_eq!(args, ["set-sink-input-volume", "41", "39321"]);
                Some(String::new())
            }
        }));
        assert_eq!(reads, 2);

        // The queue was valid, but the drawer changed/closed while the worker
        // was obtaining its authoritative snapshot.
        let live = Cell::new(0);
        assert!(!execute_pulse(
            &intent,
            60,
            || true,
            |tool, args| {
                assert_eq!((tool, args), ("pactl", ["list", "sink-inputs"].as_slice()));
                live.set(live.get() + 1);
                gate.reset();
                Some(first.clone())
            }
        ));
        assert_eq!(live.get(), 1);
        assert!(!execute_pulse(
            &intent,
            60,
            || true,
            |_, _| panic!("revoked jobs never access the provider")
        ));
    }
    const W15_INFO: &str = "Cookie: 1234:4567\n";
    const W15_SINK: &str = "Sink #9\n    Properties:\n        object.serial = \"500\"\n";

    fn w15_stream(id: u32, serial: u64, pid: u32, gain: Option<u8>, mute: &str) -> String {
        let gain = gain.map_or_else(String::new, |v| format!("Volume: mono: {} / {v}% / -1 dB\n", fixture_gain(v)));
        format!("Sink Input #{id}\nSink: 9\nMute: {mute}\n{gain}Properties:\n\t\tapplication.name = \"Twin\"\n\t\tapplication.process.binary = \"fixture\"\n\t\tsteam.app_id = \"42\"\n\t\tapplication.process.id = \"{pid}\"\n\t\tobject.serial = \"{serial}\"\n")
    }

    fn w15_start(pid: u32, ticks: u64) -> String {
        format!("{pid} (name with ) delimiter) S {} {ticks}\n", "0 ".repeat(18).trim_end())
    }

    fn w15_owner() -> AudioScope {
        AudioScope { account: 17, login: 5, playing: Some(42), playing_revision: 8 }
    }

    fn w15_intent(raw: &str, change: TrackChange) -> Intent {
        let streams = observe_pulse_tracks(&mut |tool,args| match (tool,args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(raw.into()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            ("/usr/bin/cat", ["/proc/20/stat"]) => Some(w15_start(20, 733)),
            _ => None,
        }, None).unwrap();
        let latest = Publication { owner: Some(w15_owner()), streams: &streams,
            backend: StreamBackend::ObservedPulseSinkInput };
        Intent { binding: select_stream(None, latest, &streams[0]).unwrap(),
            visit: Arc::new(AtomicBool::new(true)), gain_basis: None, owner_lease: None, write_evidence: None,
            visible_lease: None, change }
    }

    #[test]
    fn m28w_container_handoff_cannot_inherit_an_observed_mixer_intent_or_focus() {
        let row = w15_stream(41, 74, 19, Some(40), "no");
        let sibling = w15_stream(42, 75, 20, Some(25), "no");
        let with = |tags: &str| format!("{row}{tags}{sibling}");
        let a = "\t\tapplication.id = \"player.A\"\n\t\tpipewire.access.portal.app_id = \"portal.A\"\n";
        let prior = with(a);
        let old = w15_intent(&prior, TrackChange::Mute { was: false, set: true });
        let previous = w33_observed(&prior);
        assert!(serde_json::to_value(&previous[0]).unwrap().get("app_identity").is_none());
        fn live(streams: &[AppAudioStream]) -> Publication<'_> {
            Publication { owner: Some(w15_owner()), backend: StreamBackend::ObservedPulseSinkInput, streams }
        }
        assert!(old.authorize(live(&previous)).is_some());
        let since = Instant::now();
        for tags in [
            a.replace("player.A", "player.B"), a.replace("portal.A", "portal.B"),
            "\t\tapplication.id = \"player.A\"\n".into(), String::new(),
            format!("{a}\t\tapplication.id = \"player.B\"\n"),
            format!("{a}\t\tpipewire.access.portal.app_id = \"portal.B\"\n"),
        ] {
            let raw = with(&tags);
            let current = w33_observed(&raw);
            assert_eq!(current[0].app_name, current[1].app_name);
            assert_eq!(current[1].observed_pulse_volume(), Some(25));
            assert!(old.authorize(live(&current)).is_none());
            assert!(super::super::super::system::audio_mixer::route_change::lost_proven_track(
                &previous, &current));
            let mut hold = TrackFocusHold::default();
            let id = Some(old.binding.row_id());
            hold.remember(&old.binding, id, since);
            assert!(hold.valid_missing(id, Some(live(&current)), since).is_none());
            if tags.starts_with(a) {
                assert!(current[0].observed_pulse_volume().is_none());
                assert!(current[0].observed_pulse_mute().is_none());
            } else {
                // A fresh independently witnessed row can be selected, but not
                // with the old focused ID. No name/default fallback for ID 41.
                let fresh = select_stream(None, live(&current), &current[0]).unwrap();
                assert_ne!(fresh.row_id(), old.binding.row_id());
            }
            assert!(select_stream(None, live(&current), &current[1]).is_some());
            assert!(!execute_pulse(&old, 100, || true, |tool,args| match (tool,args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(raw.clone()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                _ => panic!("stale mixer action attempted {tool} {args:?}"),
            }));
        }
        // A repeated identical property is not an owner switch.
        let same = w33_observed(&with(&format!("{a}{a}")));
        assert!(old.authorize(live(&same)).is_some());
        assert!(!super::super::super::system::audio_mixer::route_change::lost_proven_track(
            &previous, &same));
    }

    #[test]
    fn m28w_container_change_between_pulse_inventories_does_not_lend_process_proof() {
        let base = w15_stream(41, 74, 19, Some(40), "no");
        let mut lists = 0;
        let streams = observe_pulse_tracks(&mut |tool,args| match (tool,args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            ("pactl", ["list", "sink-inputs"]) => {
                lists += 1;
                Some(format!("{base}\t\tpipewire.access.portal.app_id = \"org.fixture.App{lists}\"\n"))
            }
            _ => panic!("unexpected synthetic command {tool} {args:?}"),
        }, None).unwrap();
        assert_eq!(lists, 2);
        assert!(streams[0].pulse_receipt.unwrap().track_owner.is_none());
    }

    #[test]
    fn m26a_queued_relative_gain_never_overwrites_an_independent_mixer_change() {
        let seed = w15_stream(41, 74, 19, Some(40), "no");
        let mut relative = w15_intent(&seed, TrackChange::Volume(45));
        relative.gain_basis = Some(GainBasis { painted: 40, mute: Some(false), relative: true });
        let fake = |intent: &Intent, raw: &str, allowed: bool| {
            let mut current = raw.to_owned();
            let mut writes = 0;
            let result = execute_pulse(intent, 100, || true, |tool, args| match (tool,args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(current.clone()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                ("pactl", ["set-sink-input-volume", "41", val]) => {
                    writes += 1;
                    let native: u32 = val.parse().expect("native volume argument");
                    current = w15_stream(41, 74, 19, Some(45), "no")
                        .replace(&format!("mono: {} / 45%", fixture_gain(45)),
                                 &format!("mono: {native} / 45%"));
                    Some(String::new())
                }
                _ => panic!("unexpected mock command {tool} {args:?}"),
            });
            assert_eq!(writes, if allowed { 1 } else { 0 });
            assert_eq!(result, allowed);
        };
        fake(&relative, &seed, true);
        fake(&relative, &w15_stream(41, 74, 19, Some(70), "no"), false);
        fake(&relative, &w15_stream(41, 74, 19, Some(40), "yes"), false);
        fake(&relative, &w15_stream(41, 74, 19, Some(40), "unknown"), false);
        fake(&relative, &w15_stream(41, 75, 19, Some(40), "no"), false);
        // An explicit pointer target is absolute, but a late mute change is
        // still not a continuation of that gesture.
        let absolute = Intent {
            gain_basis: Some(GainBasis { painted: 40, mute: Some(false), relative: false }),
            ..relative.clone()
        };
        fake(&absolute, &w15_stream(41, 74, 19, Some(70), "no"), true);
        fake(&absolute, &w15_stream(41, 74, 19, Some(40), "yes"), false);
    }

    #[test]
    fn m6_observations_gate_gain_and_mute_independently_without_weakening_identity() {
        // Fully observed exact track identity; its two controls independently
        // require their actual value. A mute-only mixer row is useful, but
        // never an enabled game-volume slider or gain write.
        let mute_only = w15_stream(41, 74, 19, None, "no");
        let gain_only = w15_stream(41, 74, 19, Some(38), "unknown");
        let neither = w15_stream(41, 74, 19, None, "unknown");
        let both = w15_stream(41, 74, 19, Some(0), "no");
        for (raw, gain, mute) in [
            (&mute_only, None, Some(false)),
            (&gain_only, Some(38), None),
            (&neither, None, None),
            (&both, Some(0), Some(false)),
        ] {
            let streams = observe_pulse_tracks(&mut |tool,args| match (tool,args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(raw.as_str().to_owned()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                _ => None,
            }, None).unwrap();
            let latest = Publication { owner: Some(w15_owner()), streams: &streams,
                backend: StreamBackend::ObservedPulseSinkInput };
            assert_eq!(active_tracks(latest).len(), 1, "unknown remains readable inventory");
            assert_eq!(streams[0].observed_pulse_volume(), gain);
            assert_eq!(streams[0].observed_pulse_mute(), mute);
            // A self-reported process remains a mixer inventory row, but
            // only a secure server PID can admit the dedicated game control.
            assert!(select(Some(42),latest).is_none());
            let secure = w33_observed(&format!("{}\t\tpipewire.sec.pid = \"19\"\n", raw.as_str()));
            assert_eq!(select(Some(42),w37_live_game(&secure)).is_some(),gain.is_some());
            let chosen = select_stream(None, latest, &streams[0]);
            assert_eq!(chosen.is_some(), gain.is_some() || mute.is_some());
            if gain.is_none() && mute.is_none() {
                // Same exact identity with stale, previously observed values
                // cannot make the current completely unobserved row actionable.
                let mut old = parse_observed_pulse_streams(&both);
                old[0].pulse_receipt.as_mut().unwrap().track_owner =
                    streams[0].pulse_receipt.unwrap().track_owner;
                assert_eq!(old[0].observed_pulse_volume(), Some(0));
                assert!(select_stream(None, latest, &old[0]).is_none());
            }
            if let Some(binding) = chosen {
                let intent = |change| Intent { binding: binding.clone(),
                    visit: Arc::new(AtomicBool::new(true)), gain_basis: None, owner_lease: None, write_evidence: None,
                    visible_lease: None, change };
                assert_eq!(intent(TrackChange::Volume(45)).authorize(latest).is_some(), gain.is_some());
                assert_eq!(intent(TrackChange::Mute { was: false, set: true }).authorize(latest).is_some(), mute == Some(false));
                let changed_owner = AudioScope { playing_revision: 9, ..w15_owner() };
                assert!(intent(TrackChange::Volume(45)).authorize(Publication {
                    owner: Some(changed_owner), ..latest
                }).is_none());
            }
        }

        // Real fake-worker path: the same mute-only identity cannot write a
        // gain. An explicitly observed mute can be changed once, with no
        // invented gain. This exercises the existing exact daemon/PID/sink
        // readback and command gates, not just a disabled label.
        let mut current = mute_only.clone();
        let gain_intent = w15_intent(&current, TrackChange::Volume(72));
        let mute_intent = w15_intent(&current, TrackChange::Mute { was: false, set: true });
        let mut writes = 0;
        let mut command = |tool: &str, args: &[&str]| match (tool,args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(current.clone()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            ("pactl", ["set-sink-input-mute", "41", "1"]) => {
                writes += 1;
                current = w15_stream(41, 74, 19, None, "yes");
                Some(String::new())
            }
            _ => panic!("unexpected fake write {tool} {args:?}"),
        };
        assert!(!execute_pulse(&gain_intent, 80, || true, &mut command));
        assert!(execute_pulse(&mute_intent, 80, || true, &mut command));
        drop(command);
        assert_eq!(writes, 1);
        let readback = parse_observed_pulse_streams(&current);
        assert_eq!(readback[0].observed_pulse_volume(), None);
        assert_eq!(readback[0].observed_pulse_mute(), Some(true));
    }

    #[test]
    fn w15_twin_mute_preserves_gain_and_does_not_invent_zero_or_mute() {
        let second = w15_stream(42, 75, 20, None, "unknown");
        let list = |v, m| format!("{}{second}", w15_stream(41, 74, 19, v, m));
        let mut current = list(Some(38), "no");
        let unknown = parse_observed_pulse_streams(&current);
        assert_eq!(unknown[1].observed_pulse_volume(), None);
        assert_eq!(unknown[1].observed_pulse_mute(), None);
        let zero = parse_observed_pulse_streams(&list(Some(0), "no"));
        assert_eq!(zero[0].observed_pulse_volume(), Some(0));
        assert_eq!(zero[0].observed_pulse_mute(), Some(false));
        for (was, set) in [(false, true),(true,false)] {
            let intent = w15_intent(&current, TrackChange::Mute { was, set });
            let mut writes = 0;
            assert!(execute_pulse(&intent, 80, || true, |tool,args| match (tool,args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(current.clone()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                ("pactl", ["set-sink-input-mute","41",v]) => {
                    assert_eq!(*v, if set { "1" } else { "0" });
                    writes += 1;
                    current = list(Some(38), if set { "yes" } else { "no" });
                    Some(String::new())
                }
                _ => panic!("unexpected fake command: {tool} {args:?}"),
            }));
            assert_eq!(writes, 1);
        }
        assert_eq!(parse_observed_pulse_streams(&current)[0].observed_pulse_volume(), Some(38));
    }

    #[test]
    fn m49r_mute_round_trip_preserves_each_track_across_app_switch_and_reorder() {
        use std::cell::Cell;

        // Two tracks for one game and a same-named track for another game.
        // Each entry retains distinct native level and mute observations.
        let order = [41, 42, 47];
        let mut levels = BTreeMap::from([
            (41, (74, 19, 38, false)),
            (42, (75, 19, 62, true)),
            (47, (80, 20, 57, false)),
        ]);
        let raw = |order: &[u32], levels: &BTreeMap<u32, (u64, u32, u8, bool)>| {
            order.iter().map(|id| {
                let (serial, pid, gain, muted) = levels[id];
                let row = w15_stream(*id, serial, pid, Some(gain), if muted { "yes" } else { "no" });
                if *id == 47 {
                    row.replace("steam.app_id = \"42\"", "steam.app_id = \"99\"")
                } else {
                    row
                }
            }).collect::<String>()
        };
        let static_reply = |tool: &str, args: &[&str]| {
            match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                ("/usr/bin/cat", ["/proc/20/stat"]) => Some(w15_start(20, 733)),
                _ => panic!("unexpected in-memory request: {tool} {args:?}"),
            }
        };
        let observe = |raw: &str| {
            observe_pulse_tracks(&mut |tool, args| {
                if (tool, args) == ("pactl", ["list", "sink-inputs"].as_slice()) {
                    Some(raw.to_owned())
                } else {
                    static_reply(tool, args)
                }
            }, None).unwrap()
        };
        let bind = |p: Publication<'_>, index: u32, live: &Arc<AtomicBool>| {
            let tracks = active_tracks(p);
            assert_eq!(tracks.iter().map(|s| s.stream_id.as_str()).collect::<Vec<_>>(), ["41", "42", "47"]);
            let track = tracks.into_iter().find(|s| s.stream_id == index.to_string()).unwrap();
            let was = track.observed_pulse_mute().unwrap();
            Intent {
                binding: select_stream(None, p, track).unwrap(),
                // A synthetic visit signal, equivalent to the host's
                // old-area revocation, without running an actual host.
                visit: Arc::clone(live),
                gain_basis: None,
                owner_lease: None, write_evidence: None,
                visible_lease: None,
                change: TrackChange::Mute { was, set: !was },
            }
        };
        let a = w15_owner();
        let b = AudioScope { playing: Some(99), playing_revision: 9, ..a };
        let a_return = AudioScope { playing_revision: 10, ..a };
        let visit = Arc::new(AtomicBool::new(true));
        let initial = observe(&raw(&order, &levels));
        let a_first = Publication {
            backend: StreamBackend::ObservedPulseSinkInput, owner: Some(a), streams: &initial,
        };
        let old = bind(a_first, 41, &visit);
        let pending_peer = bind(a_first, 42, &visit);
        assert_eq!(old.authorize(a_first), Some(("41", TrackChange::Mute { was: false, set: true })));

        let shuffled = [47, 42, 41];
        let mut writes = Vec::new();
        let write = |intent: &Intent, levels: &mut BTreeMap<u32, (u64, u32, u8, bool)>,
                     writes: &mut Vec<(u32, bool)>, new_order: &[u32]| {
            let roster = Cell::new(order.as_slice());
            execute_pulse(intent, 80, || true, |tool, args| match (tool, args) {
                ("pactl", ["list", "sink-inputs"]) => Some(raw(roster.get(), levels)),
                ("pactl", ["set-sink-input-mute", id, bit]) => {
                    assert!(matches!(*bit, "0" | "1"));
                    let target = id.parse::<u32>().unwrap();
                    let set = *bit == "1";
                    writes.push((target, set));
                    levels.get_mut(&target).unwrap().3 = set;
                    roster.set(new_order);
                    Some(String::new())
                }
                _ => static_reply(tool, args),
            })
        };
        assert!(write(&old, &mut levels, &mut writes, &shuffled));

        let reordered = observe(&raw(&shuffled, &levels));
        assert!(old.authorize(Publication { streams: &reordered, ..a_first }).is_none(),
            "the old On proposal was spent by the observed mute");
        let b_view = Publication { owner: Some(b), streams: &reordered, ..a_first };
        assert!(pending_peer.authorize(b_view).is_none(), "scope change rejects old app's peer");
        visit.store(false, Ordering::Release);
        assert!(!execute_pulse(&pending_peer, 80, || true, |_, _| {
            panic!("retired visit cannot ask even the synthetic provider")
        }));

        let current = bind(b_view, 47, &Arc::new(AtomicBool::new(true)));
        assert!(write(&current, &mut levels, &mut writes, &shuffled));
        let returned = observe(&raw(&shuffled, &levels));
        let a_view = Publication { owner: Some(a_return), streams: &returned, ..a_first };
        let unmute = bind(a_view, 41, &Arc::new(AtomicBool::new(true)));
        assert_eq!(unmute.authorize(a_view), Some(("41", TrackChange::Mute { was: true, set: false })));
        assert!(write(&unmute, &mut levels, &mut writes, &order));

        assert_eq!(writes, [(41, true), (47, true), (41, false)]);
        assert_eq!(levels, BTreeMap::from([
            (41, (74, 19, 38, false)), (42, (75, 19, 62, true)), (47, (80, 20, 57, true)),
        ]));
    }

    #[test]
    fn m49r_mute_contact_dies_on_reflow_scope_change_or_new_readback() {
        let off = ControlObservation {
            gain_visible: true, observed_mute: Some(false), mute_visible: true,
        };
        let on = ControlObservation { observed_mute: Some(true), ..off };
        let unknown = ControlObservation { observed_mute: None, ..off };
        // Same control/input meaning can continue. A held pad action or
        // pointer contact may not continue on a replacement, changed
        // readback, or offscreen mute row, independently of gain visibility.
        assert_eq!(off.continues(off, true), (true, true));
        assert_eq!(off.continues(off, false), (false, false));
        assert_eq!(off.continues(on, true), (false, false));
        assert_eq!(off.continues(unknown, true), (false, false));
        assert_eq!(off.continues(ControlObservation { mute_visible: false, ..off }, true),
            (true, false));
        assert_eq!(on.continues(on, true), (true, true));

        let first = Rect::from_min_max(Pos2::new(10.0, 90.0), Pos2::new(200.0, 140.0));
        let moved = first.translate(vec2(0.0, 60.0));
        let pointer = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        let origin = first.center();
        let contact = track_drag_contact(&[pointer(origin, true)], None, true, false,
            |pos| first.contains(pos)).expect("original physical mouse contact");
        assert!(mute_release_matches(&[pointer(origin, false)], contact, first, false));
        assert!(!mute_release_matches(&[pointer(origin, false)], contact, moved, false),
            "release at the old location cannot be awarded to the moved control");
        let crossed = [Event::PointerMoved(origin), pointer(moved.center(), false)];
        assert!(!mute_release_matches(&crossed, contact, moved, false),
            "same release with old path is not a current hit");
        let fresh = moved.center();
        let contact = track_drag_contact(&[pointer(fresh, true)], None, true, false,
            |pos| moved.contains(pos)).expect("fresh physical contact in new bounds");
        assert!(mute_release_matches(&[pointer(fresh, false)], contact, moved, false));
    }

    #[test]
    fn w15_rejects_replaced_scope_process_service_endpoint_scroll_and_late_reply() {
        let raw = w15_stream(41, 74, 19, Some(38), "no");
        let intent = w15_intent(&raw, TrackChange::Volume(45));
        let mut streams = parse_observed_pulse_streams(&raw);
        streams[0].pulse_receipt = Some(intent.binding.receipt);
        for scope in [AudioScope { login: 6, ..w15_owner() }, AudioScope { playing_revision: 9, ..w15_owner() }] {
            assert!(intent.authorize(Publication { owner: Some(scope), streams: &streams,
                backend: StreamBackend::ObservedPulseSinkInput }).is_none());
        }
        for fault in ["process","daemon","sink","late","scrolled"] {
            let mut writes = 0;
            let mut intent = intent.clone();
            let lease = Arc::new(AtomicBool::new(true));
            intent.visible_lease = Some(Arc::clone(&lease));
            let result = execute_pulse(&intent, 80, || true, |tool,args| match (tool,args) {
                ("pactl", ["info"]) => Some(if fault == "daemon" || (fault == "late" && writes == 1) {
                    "Cookie: 8080:8080\n"
                } else { W15_INFO }.into()),
                ("pactl", ["list", "sinks"]) => Some(if fault == "sink" { W15_SINK.replace("500","501") }
                    else { W15_SINK.into() }),
                ("pactl", ["list", "sink-inputs"]) => Some(if writes == 0 { raw.clone() }
                    else { w15_stream(41, 74, 19, Some(45), "no") }),
                ("/usr/bin/cat", ["/proc/19/stat"]) => {
                    if fault == "scrolled" { lease.store(false, Ordering::Release); }
                    Some(w15_start(19, if fault == "process" { 734 } else { 732 }))
                }
                ("pactl", ["set-sink-input-volume","41","29491"]) => { writes += 1; Some(String::new()) }
                _ => panic!("unexpected fake command: {tool} {args:?}"),
            });
            assert!(!result, "{fault}");
            assert_eq!(writes, if fault == "late" { 1 } else { 0 }, "{fault}");
        }
    }


    #[test]
    fn w43_fresh_inventory_cannot_write_a_reused_or_rerouted_track() {
        let picked = w15_stream(41, 74, 19, Some(38), "no");
        let twin = w15_stream(42, 75, 19, Some(62), "no");
        let old = format!("{picked}{twin}");
        let intent = w15_intent(&old, TrackChange::Volume(45));
        let moved = picked.replace("Sink: 9\n", "Sink: 10\n");
        let renamed = picked.replace("\"Twin\"", "\"Renamed\"");
        let recycled = w15_stream(41, 81, 19, Some(38), "no");
        let reused = twin.replacen("Input #42", "Input #41", 1);
        let new_index = picked.replacen("Input #41", "Input #43", 1);
        let sinks = format!("{W15_SINK}Sink #10\nProperties:\nobject.serial = \"501\"\n");

        for (label, refreshed) in [
            ("Bluetooth fallback", Some(format!("{moved}{twin}"))),
            ("old label replaced", Some(format!("{renamed}{twin}"))),
            ("recycled id", Some(format!("{recycled}{twin}"))),
            ("twin takes old id", Some(format!("{new_index}{reused}"))),
            ("delayed list failed", None),
        ] {
            let mut reads = 0;
            let mut writes = 0;
            assert!(!execute_pulse(&intent, 80, || true, |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(sinks.clone()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                ("pactl", ["list", "sink-inputs"]) => {
                    reads += 1;
                    match reads {
                        1 => Some(old.clone()),
                        2 => refreshed.clone(),
                        _ => panic!("unexpected retry after {label}"),
                    }
                }
                ("pactl", ["set-sink-input-volume", ..]) => {
                    writes += 1;
                    None
                }
                _ => panic!("unexpected fake call {tool} {args:?}"),
            }), "{label}");
            assert_eq!((reads, writes), (2, 0), "{label}");
        }
    }

    #[test]
    fn w52_mixer_checks_process_birth_after_each_fresh_track_list() {
        let picked = w15_stream(41, 74, 19, Some(38), "no");
        let other = w15_stream(42, 75, 20, Some(62), "no")
            .replace("fixture", "other-bin")
            .replace("steam.app_id = \"42\"", "steam.app_id = \"43\"");
        let before = format!("{picked}{other}");
        let after = format!("{other}{}", w15_stream(41, 74, 19, Some(38), "yes"));
        let intent = w15_intent(&before, TrackChange::Mute { was: false, set: true });

        for (change_at, disappeared, accepted, expected_writes) in [
            (None, false, true, 1),
            (Some(2), false, false, 0),
            (Some(4), false, false, 1),
            (Some(4), true, false, 1),
        ] {
            let (mut lists, mut probes, mut writes) = (0, 0, 0);
            let result = execute_pulse(&intent, 80, || true, |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => {
                    lists += 1;
                    Some(if writes == 0 { before.clone() } else { after.clone() })
                }
                ("/usr/bin/cat", ["/proc/19/stat"]) => {
                    probes += 1;
                    assert_eq!(lists, probes, "each list must precede its process check");
                    if Some(probes) == change_at {
                        (!disappeared).then(|| w15_start(19, 900))
                    } else {
                        Some(w15_start(19, 732))
                    }
                }
                ("pactl", ["set-sink-input-mute", "41", "1"]) => {
                    assert_eq!((lists, probes, writes), (2, 2, 0));
                    writes += 1;
                    Some(String::new())
                }
                _ => panic!("unexpected fake call {tool} {args:?}"),
            });
            assert_eq!((result, writes), (accepted, expected_writes));
            assert_eq!((lists, probes), if expected_writes == 0 { (2, 2) } else { (4, 4) });
        }
    }

    #[test]
    fn w52_mixer_final_route_probe_cannot_outlive_selected_process_or_deadline() {
        use std::cell::Cell;
        let raw = w15_stream(41, 74, 19, Some(38), "no");
        let after = w15_stream(41, 74, 19, Some(38), "yes");
        for (exit_info, expiry_info, expected_writes, accepted) in [
            (None, None, 1, true),
            (Some(2), None, 0, false), // exits during final pre-write cookie probe
            (Some(4), None, 1, false), // exits during final readback cookie probe
            (None, Some(2), 0, false), // original lease deadline expires
        ] {
            let intent = w15_intent(&raw, TrackChange::Mute { was: false, set: true });
            let fresh = Cell::new(true);
            let (mut info, mut lists, mut probes, mut writes) = (0, 0, 0, 0);
            let mut live_process = true;
            let result = execute_pulse(&intent, 80, || fresh.get(), |tool, args| match (tool, args) {
                ("pactl", ["info"]) => {
                    info += 1;
                    if Some(info) == exit_info { live_process = false; }
                    if Some(info) == expiry_info { fresh.set(false); }
                    Some(W15_INFO.into())
                }
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => {
                    lists += 1;
                    Some(if writes == 0 { raw.clone() } else { after.clone() })
                }
                ("/usr/bin/cat", ["/proc/19/stat"]) => {
                    probes += 1;
                    assert_eq!(lists, probes, "no unnecessary repeated probes");
                    if probes % 2 == 0 {
                        assert_eq!(info, probes, "last selected birth proof follows final route/cookie");
                    }
                    live_process.then(|| w15_start(19, 732))
                }
                ("pactl", ["set-sink-input-mute", "41", "1"]) => {
                    writes += 1;
                    Some(String::new())
                }
                _ => panic!("unexpected synthetic worker call"),
            });
            assert_eq!((result, writes), (accepted, expected_writes));
            assert_eq!((lists, probes, info), if writes == 0 { (2, 2, 2) } else { (4, 4, 4) });
        }
    }

    #[test]
    fn w52_route_serial_reuse_between_lists_never_authorizes_old_gain() {
        let raw=w37_secure_game_track(41,74,19,38);
        let intent=w15_intent(&raw,TrackChange::Volume(45));
        for final_sink in [None,Some(W15_SINK.replace("500","501")),
            Some(format!("{W15_SINK}{W15_SINK}"))] {
            let (mut sink_reads,mut writes)=(0,0);
            let result=execute_pulse(&intent,80,||true,|tool,args|match(tool,args) {
                ("pactl",["info"])=>Some(W15_INFO.into()),
                ("pactl",["list","sink-inputs"])=>Some(raw.clone()),
                ("pactl",["list","sinks"])=>{
                    sink_reads+=1;
                    if sink_reads==1 {Some(W15_SINK.into())}else{final_sink.clone()}
                },
                ("/usr/bin/cat",["/proc/19/stat"])=>Some(w15_start(19,732)),
                ("pactl",["set-sink-input-volume",..])=>{writes+=1;None},
                _=>panic!("unexpected synthetic command"),
            });
            assert!(!result);
            assert_eq!((sink_reads,writes),(2,0));
        }
        let mut sink_reads=0;
        let rows=observe_pulse_tracks(&mut |tool,args|match(tool,args) {
            ("pactl",["info"])=>Some(W15_INFO.into()),
            ("pactl",["list","sink-inputs"])=>Some(raw.clone()),
            ("pactl",["list","sinks"])=>{
                sink_reads+=1;
                Some(if sink_reads==1{W15_SINK.to_owned()}else{W15_SINK.replace("500","501")})
            },
            ("/usr/bin/cat",["/proc/19/stat"])=>Some(w15_start(19,732)),
            _=>panic!("unexpected synthetic command"),
        },None).unwrap();
        assert_eq!(sink_reads,2);
        assert_eq!(rows[0].observed_pulse_volume(),Some(38)); // still general inventory
        assert!(rows[0].pulse_receipt.unwrap().track_owner.is_none());
        assert!(select(Some(42),w37_live_game(&rows)).is_none());
    }


    // Offline command fixture, including both stable sink identities. It
    // never opens audio, changes the default sink or touches a real process.
    fn hotplug_tracks(raw:&str)->Vec<AppAudioStream>{
        named_hotplug_tracks(raw, "bluez.fixture.first")
    }

    fn named_hotplug_tracks(raw: &str, name: &str) -> Vec<AppAudioStream> {
        let sinks=format!("{W15_SINK}Sink #11\n    Name: {name}\n    Properties:\n        object.serial = \"502\"\n");
        observe_pulse_tracks(&mut |tool,args|match(tool,args){
            ("pactl",["info"])=>Some(W15_INFO.into()),
            ("pactl",["list","sink-inputs"])=>Some(raw.to_owned()),
            ("pactl",["list","sinks"])=>Some(sinks.clone()),
            ("/usr/bin/cat",["/proc/19/stat"])=>Some(w15_start(19,732)),
            ("/usr/bin/cat",["/proc/20/stat"])=>Some(w15_start(20,733)),
            _=>panic!("unexpected synthetic hotplug command"),
        },None).unwrap()
    }

    #[test]
    fn m24p_unpainted_route_return_retires_old_gain_gesture_even_with_same_row() {
        let streams = hotplug_tracks(&w37_secure_game_track(41, 74, 19, 38));
        let publication = w37_live_game(&streams);
        let binding = select_stream(None, publication, &streams[0]).unwrap();
        let id = binding.row_id();
        let pad = Gesture::Pad { previous: Some(id), current: Some(id) };
        let pressed = Gesture::Pointer { pressed: true, down: true, released: false, captured: true };
        let released = Gesture::Pointer { pressed: false, down: false, released: true, captured: true };
        let mut gate = Gate::default();
        assert!(gate.reduce(1, Some(&binding), pad, false, None).is_none());
        let old = gate.reduce(2, Some(&binding), pressed, false, Some(45)).unwrap();
        // A -> B -> A in the monitor before the next paint. The route
        // revision is consumed by Panel even if all final row fields match.
        gate.retire_route_gestures();
        assert!(!old.active() && old.authorize(publication).is_none());
        assert!(gate.reduce(3, Some(&binding), released, false, Some(5)).is_none());
        assert!(gate.reduce(4, Some(&binding), released, false, Some(5)).is_none());
        let fresh = gate.reduce(5, Some(&binding), pressed, false, Some(50)).unwrap();
        assert_eq!(fresh.authorize(publication), Some(("41", TrackChange::Volume(50))));
        assert!(!Arc::ptr_eq(&old.visit, &fresh.visit));
    }

    #[test]
    fn m27z_same_pid_outlet_gap_and_bluetooth_rebuild_require_a_fresh_game_step() {
        use crate::bigpicture::system::audio_mixer::route_change::lost_proven_track;

        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let sibling = w37_secure_game_track(41, 74, 19, 38);
        let target = w37_secure_game_track(42, 75, 19, 21);
        let clean = hotplug_tracks(&format!("{sibling}{target}"));
        let initial = w37_live_game(&clean);
        let id = select_stream(Some(42), initial, &clean[1]).unwrap().row_id();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
        let mut gate = Gate::default();
        let mut focus = Focus::default();
        focus.current = Some(id);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), initial, 0, vec![]).is_none());
        let old = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), initial, 1, vec![]).unwrap();
        assert_eq!(old.authorize(initial), Some(("42", TrackChange::Volume(26))));

        // Both streams still share PID, game and label. Only the target's
        // node properties are torn. Neither property order may make the
        // internal outlet a game control or promote the sibling in its place.
        let group = "aurora.accessibility.mono.313-4";
        for (field, value, other) in [
            ("node.name", format!("{group}.out"), format!("node.group = \"{group}\"")),
            ("node.group", group.to_owned(), format!("node.name = \"{group}.out\"")),
        ] {
            for (a, b) in [(value.as_str(), "other"), ("other", value.as_str())] {
                let props = format!("\t\t{field} = \"{a}\"\n\t\t{other}\n\t\t{field} = \"{b}\"\n");
                let raw = format!("{target}{props}{sibling}");
                let gap = hotplug_tracks(&raw);
                let seen = &gap[0];
                assert_eq!(seen.stream_id, "42");
                assert_eq!((seen.observed_pulse_volume(), seen.observed_pulse_mute()), (None, None));
                assert!(!parse_pulse_stream_sample(&raw).gains.contains_key("42"));
                assert_eq!(gap[1].observed_pulse_volume(), Some(38));
                assert!(old.authorize(w37_live_game(&gap)).is_none());
                assert!(lost_proven_track(&clean, &gap));
                assert!(!lost_proven_track(&gap, &clean));
            }
        }
        // The monitor saw the gap and advances the route revision, even if
        // no paint occurred in it. The old ticket cannot reach any backend.
        gate.retire_route_gestures();
        assert!(!old.active());
        assert!(!execute_pulse(&old, 100, || true, |_, _| panic!("retired gesture touched provider")));

        let new_row = w37_secure_game_track(42, 91, 19, 63).replace("Sink: 9\n", "Sink: 11\n");
        let rebuilt = hotplug_tracks(&format!("{new_row}{sibling}"));
        assert!(lost_proven_track(&clean, &rebuilt));
        let current = w37_live_game(&rebuilt);
        let new_id = select_stream(Some(42), current, &rebuilt[0]).unwrap().row_id();
        assert_ne!(new_id, id);
        focus.current = Some(new_id);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), current, 0, vec![]).is_none());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), current, 1, vec![]).is_none(),
            "held repeat after route retirement must not write without a fresh direction edge");
        let fresh_right = vec![Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }];
        let fresh = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), current, 1, fresh_right).unwrap();
        assert_eq!(fresh.authorize(current), Some(("42", TrackChange::Volume(68))));
        assert!(fresh.authorize(initial).is_none());
        let renamed = named_hotplug_tracks(&format!("{sibling}{new_row}"), "bluez.fixture.renamed");
        assert!(!lost_proven_track(&rebuilt, &renamed));
        assert_eq!(fresh.authorize(w37_live_game(&renamed)), Some(("42", TrackChange::Volume(68))));
    }

    #[test]
    fn w52_hotplug_same_track_focus_does_not_reuse_route_write_or_touch(){
        let raw=w37_secure_game_track(41,74,19,38);
        let moved_raw=raw.replace("Sink: 9\n","Sink: 11\n").replace("Mute: no\n","Mute: yes\n");
        let a=hotplug_tracks(&raw);
        let b=hotplug_tracks(&moved_raw);
        let p=w37_live_game(&a);let q=w37_live_game(&b);
        let old=select_stream(None,p,&a[0]).unwrap();
        let current=select_stream(None,q,&b[0]).unwrap();
        assert_eq!(old.row_id(),current.row_id()); // same proven track navigation
        assert_ne!(old,current); // strict command route deliberately different
        assert!(old.verified_stream(q).is_none());
        assert_eq!(b[0].observed_pulse_mute(),Some(true));
        let id=old.row_id();
        let pad=Gesture::Pad{previous:Some(id),current:Some(id)};
        let pressed=Gesture::Pointer{pressed:true,down:true,released:false,captured:true};
        let released=Gesture::Pointer{pressed:false,down:false,released:true,captured:true};
        let mut gate=Gate::default();
        assert!(gate.reduce(1,Some(&old),pad,false,None).is_none());
        let original=gate.reduce(2,Some(&old),pressed,false,Some(45)).unwrap();
        assert!(original.active());
        assert!(gate.reduce(3,Some(&current),released,false,Some(5)).is_none());
        assert!(!original.active() && original.authorize(q).is_none());
        assert!(!execute_pulse(&original,100,||true,|_,_|panic!("retired route reached worker")));
        assert!(gate.reduce(4,Some(&current),released,false,Some(5)).is_none());
        let fresh=gate.reduce(5,Some(&current),pressed,false,Some(50)).unwrap();
        assert_eq!(fresh.authorize(q),Some(("41",TrackChange::Volume(50))));
        let recreated=hotplug_tracks(&moved_raw.replace("object.serial = \"74\"","object.serial = \"99\""));
        let r=w37_live_game(&recreated);
        let new=select_stream(None,r,&recreated[0]).unwrap();
        assert_ne!(new.row_id(),current.row_id());
        assert!(gate.reduce(6,Some(&new),released,false,Some(7)).is_none());
        assert!(!fresh.active());
    }

    #[test]
    fn w52_passive_mixer_rechecks_positive_track_before_publishing_current_levels(){
        let first=w37_secure_game_track(41,74,19,38);
        let same=w37_secure_game_track(41,74,19,0).replace("Mute: no\n","Mute: yes\n");
        let moved=same.replace("Sink: 9\n","Sink: 11\n");
        let replacement=moved.replace("object.serial = \"74\"","object.serial = \"99\"");
        let sinks=format!("{W15_SINK}Sink #11\n    Properties:\n        object.serial = \"502\"\n");
        for (latest,expected,proof) in [
            (same.as_str(),Some((Some(0),Some(true))),true),
            (moved.as_str(),Some((Some(0),Some(true))),false),
            (replacement.as_str(),Some((Some(0),Some(true))),false),
            ("",None,false),
        ]{
            let (mut lists,mut births)=(0,0);
            let rows=observe_pulse_tracks(&mut |tool,args|match(tool,args){
                ("pactl",["info"])=>Some(W15_INFO.into()),
                ("pactl",["list","sink-inputs"])=>{lists+=1;Some(if lists==1{first.clone()}else{latest.to_owned()})},
                ("pactl",["list","sinks"])=>Some(sinks.clone()),
                ("/usr/bin/cat",["/proc/19/stat"])=>{births+=1;Some(w15_start(19,732))},
                _=>panic!("unexpected synthetic passive command"),
            },None).unwrap();
            assert_eq!((lists,births),(2,1));
            assert_eq!(rows.first().map(|s|(s.observed_pulse_volume(),s.observed_pulse_mute())),expected);
            assert_eq!(rows.first().is_some_and(|s|s.pulse_receipt.is_some_and(|r|r.track_owner.is_some())),proof);
        }
        let mut lists=0;
        let empty=observe_pulse_tracks(&mut |tool,args|match(tool,args){
            ("pactl",["info"])=>Some(W15_INFO.into()),
            ("pactl",["list","sink-inputs"])=>{lists+=1;Some(String::new())},
            ("pactl",["list","sinks"])=>Some(sinks.clone()),
            _=>panic!("empty inventory must not probe a process"),
        },None).unwrap();
        assert!(empty.is_empty());assert_eq!(lists,1);
    }

    #[test]
    fn w52_hotplug_missing_mixer_focus_rearms_only_exact_return_and_mute_readback(){
        let first=w37_secure_game_track(41,74,19,38);
        let second=w37_secure_game_track(42,75,19,21);
        let initial=hotplug_tracks(&format!("{first}{second}"));
        let now_second=second.replace("Sink: 9\n","Sink: 11\n").replace("Mute: no\n","Mute: yes\n");
        let returned=hotplug_tracks(&format!("{first}{now_second}"));
        let replacement=hotplug_tracks(&format!("{first}{}",now_second.replace("object.serial = \"75\"","object.serial = \"90\"")));
        let p=w37_live_game(&initial);let q=w37_live_game(&returned);let r=w37_live_game(&replacement);
        let exact=select_stream(None,p,&initial[1]).unwrap();
        let new=select_stream(None,q,&returned[1]).unwrap();
        let replacement=select_stream(None,r,&replacement[1]).unwrap();
        assert_eq!(exact.row_id(),new.row_id());assert_ne!(new.row_id(),replacement.row_id());
        let id=qa_id(&format!("{}:mute",exact.row_key()));
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|opts|opts.max_passes=1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut focus=Focus::default();
        focus.current=Some(id);
        let mut mixer=Mixer::default();
        let theme=Theme::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(800.,900.));
        let mut draw=|latest:Option<Publication<'_>>,press:bool|{
            let mut result=None;let mut observed=false;
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let before=focus.current;
                focus.begin_drawer(ui,None,press,|_|false,false);
                let mut rows=DrawerRows{ui,theme:&theme,focus:&mut focus,clip:screen,
                    span:Rangef::new(120.,640.),y:60.,s:1.,active:true,place:Place::Page,open_style:true};
                result=mixer.draw(&mut rows,Step{item:before,delta:0},latest,true,false);
                observed=rows.focus.exists(id);
                rows.focus.end(&[exact.row_id()],exact.row_id());
            });
            textures.finish(&mut output);
            (result,focus.current,observed)
        };
        assert!(draw(Some(p),false).0.is_none());
        let old=draw(Some(p),true).0.expect("fresh same mute");
        assert_eq!(old.authorize(p),Some(("42",TrackChange::Mute{was:false,set:true})));
        let (sent,focused,registered)=draw(None,true);
        assert!(sent.is_none() && registered && focused==Some(id));
        assert!(!old.active());
        let (sent,focused,registered)=draw(Some(q),true);
        assert!(sent.is_none() && registered && focused==Some(id)); // old confirm is not a new visit
        assert!(draw(Some(q),false).0.is_none());
        let new=draw(Some(q),true).0.expect("new explicit mute gesture and readback");
        assert_eq!(new.authorize(q),Some(("42",TrackChange::Mute{was:true,set:false})));
        assert!(draw(None,false).0.is_none());assert!(!new.active());
        let (sent,focused,registered)=draw(Some(r),true);
        assert!(sent.is_none() && !registered && focused!=Some(id));
    }

    #[test]
    fn w52_hotplug_missing_focus_scope_expiry_and_explicit_move_fail_closed(){
        let streams=hotplug_tracks(&w37_secure_game_track(41,74,19,38));
        let p=w37_live_game(&streams);
        let b=select_stream(None,p,&streams[0]).unwrap();
        let now=Instant::now();
        let mut hold=TrackFocusHold::default();let id=b.row_id();
        hold.remember(&b,Some(id),now);
        assert_eq!(hold.valid_missing(Some(id),None,now+Duration::from_secs(4)),Some(id));
        assert!(hold.valid_missing(Some(id),None,now+MISSING_TRACK_FOCUS_MAX).is_none());
        hold.remember(&b,Some(id),now);
        assert!(hold.valid_missing(Some(Id::new("other-row")),None,now).is_none());
        hold.remember(&b,Some(id),now);
        assert!(hold.valid_missing(Some(id),Some(Publication{owner:Some(AudioScope{account:999,..w15_owner()}),..p}),now).is_none());
        let mute_id=qa_id(&format!("{}:mute",b.row_key()));
        hold.remember(&b,Some(mute_id),now);
        let mut gate=Gate::default();
        gate.displayed=Some(b);
        gate.gain_rect=Some(egui::Rect::from_min_size(Pos2::ZERO,vec2(20.,20.)));
        hold.remember_gate(&gate,Some(mute_id),now+Duration::from_secs(7));
        assert!(hold.valid_missing(Some(mute_id),None,now+MISSING_TRACK_FOCUS_MAX).is_none(),
            "the sibling gain must not extend missing mute focus");
    }

    #[test]
    fn m26s_missing_dedicated_focus_rejects_known_reuse_before_full_track_proof_returns() {
        let raw = w37_secure_game_track(41, 74, 19, 38);
        let streams = hotplug_tracks(&raw);
        let live = w37_live_game(&streams);
        let binding = select(Some(42), live).unwrap();
        let id = binding.row_id();
        let now = Instant::now();
        let next = now + Duration::from_secs(1);
        let mut hold = TrackFocusHold::default();
        let moved = hotplug_tracks(&raw.replace("Sink: 9\n", "Sink: 11\n"));
        hold.remember(&binding, Some(id), now);
        assert_eq!(hold.valid_missing(Some(id), Some(w37_live_game(&moved)), next), Some(id));
        assert_eq!(select(Some(42), w37_live_game(&moved)).unwrap().row_id(), id);

        let mut incomplete = streams[0].clone();
        incomplete.pulse_receipt.as_mut().unwrap().track_owner = None;
        let same_name = hotplug_tracks(&w37_secure_game_track(55, 91, 20, 77)
            .replace("steam.app_id = \"42\"", "steam.app_id = \"99\""));
        assert_eq!(incomplete.app_name, same_name[0].app_name);
        let interim = [same_name[0].clone(), incomplete.clone()];
        assert_eq!(hold.valid_missing(Some(id), Some(w37_live_game(&interim)), next), Some(id));
        assert!(select(Some(42), w37_live_game(&interim)).is_none(), "focus cannot arm a torn sample");

        // Keep the reused numeric ID and serial, but vary independently
        // reported identities while none can prove the old exact route.
        for replacement in [
            {
                let mut row = incomplete.clone();
                row.pulse_receipt.as_mut().unwrap().process_pid = Some(20);
                row
            },
            {
                let mut row = incomplete.clone();
                row.secure_pid = Some(20);
                row.pulse_receipt = None;
                row
            },
            {
                let mut row = incomplete.clone();
                row.app_id = Some(99);
                row
            },
            {
                let mut row = streams[0].clone();
                let proof = row.pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap();
                proof.process_start += 1;
                proof.sink_serial = 0;
                row
            },
        ] {
            hold.remember(&binding, Some(id), now);
            let current = [replacement];
            assert!(hold.valid_missing(Some(id), Some(w37_live_game(&current)), next).is_none());
            assert!(hold.valid_missing(Some(id), Some(live), next).is_none(),
                "recovery must not restore a retired unavailable anchor");
        }
    }

    #[test]
    fn m26s_game_handoff_retires_held_input_and_rebases_a_fresh_step_on_observed_gain() {
        let a = hotplug_tracks(&w37_secure_game_track(41, 74, 19, 38));
        let a = w37_live_game(&a);
        let b_tracks = hotplug_tracks(&w37_secure_game_track(43, 75, 20, 51)
            .replace("steam.app_id = \"42\"", "steam.app_id = \"99\""));
        let b_new = hotplug_tracks(&w37_secure_game_track(43, 75, 20, 61)
            .replace("steam.app_id = \"42\"", "steam.app_id = \"99\""));
        let b_owner = AudioScope { playing: Some(99), playing_revision: 9, ..w15_owner() };
        let b = Publication { owner: Some(b_owner), streams: &b_tracks, ..a };
        let later = Publication { streams: &b_new, ..b };
        assert_eq!(a.streams[0].app_name, b.streams[0].app_name);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        let a_id = select(Some(42), a).unwrap().row_id();
        let b_id = select(Some(99), b).unwrap().row_id();
        assert_ne!(a_id, b_id);
        focus.current = Some(a_id);
        let _a = SyntheticLaunch::new(w52_observed_launch());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), a, 0, vec![]).is_none());
        let old = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), a, 0, pointer(true))
            .expect("fresh A press");
        assert!(gate.pointer_owner && old.active());
        assert_eq!(old.authorize(a).map(|(id, _)| id), Some("41"));

        let _b = SyntheticLaunch::new(SteamLaunch { scope: b_owner, app: 99, process: (20, 733) });
        focus.current = Some(b_id);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(99), b, 0, pointer(false)).is_none());
        assert!(!old.active() && !gate.pointer_owner);
        assert!(!execute_pulse(&old, 100, || true, |_, _| panic!("old game reached the provider")));
        let fresh = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(99), b, 1, vec![])
            .expect("fresh explicit nudge on current B");
        assert_eq!(fresh.authorize(b), Some(("43", TrackChange::Volume(56))));
        assert!(fresh.authorize(later).is_none(), "51% paint is not the later 61% readback");
        let next = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(99), later, 1, vec![])
            .expect("fresh nudge is based on current observed gain");
        assert_eq!(next.authorize(later), Some(("43", TrackChange::Volume(66))));
    }

    #[test]
    fn w52_hotswap_sink_claims_survive_torn_and_duplicate_rows() {
        const UNRELATED: &str = "Sink #11\n    Properties:\n        object.serial = \"502\"\n";
        let stable = format!("{W15_SINK}{UNRELATED}");
        for competing in [
            "Sink #10\n    Properties:\n        object.serial = \"500\"\n        object.serial = \"501\"\n",
            "Sink #10\n    Properties:\n        object.serial = \"500\"\n        object.serial = \"malformed\"\n",
            "Sink #10\n    Properties:\n        object.serial = \"500\"\nSink #10\n    Properties:\n        object.serial = \"501\"\n",
        ] {
            assert_eq!(sink_serials(&format!("{stable}{competing}")), BTreeMap::from([(11, 502)]));
            assert_eq!(sink_serials(&format!("{competing}{stable}")), BTreeMap::from([(11, 502)]));
        }
        let unrelated_torn = "Sink #10\n    Properties:\n        object.serial = \"501\"\n        object.serial = \"malformed\"\n";
        assert_eq!(sink_serials(&format!("{stable}{unrelated_torn}")), BTreeMap::from([(9, 500), (11, 502)]));
        assert_eq!(sink_serials(&stable.replace('\n', "\r\n")), BTreeMap::from([(9, 500), (11, 502)]));
    }

    #[test]
    fn w52_hotswap_fake_worker_does_not_write_or_confirm_an_unproven_route() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let picked = w37_secure_game_track(41, 74, 19, 38);
        let sibling = w37_secure_game_track(42, 75, 19, 62).replace("Sink: 9\n", "Sink: 11\n");
        let original = format!("{picked}{sibling}");
        let switched_route = format!("{}{sibling}", picked.replace("Sink: 9\n", "Sink: 11\n"));
        let stable = format!("{W15_SINK}Sink #11\n    Properties:\n        object.serial = \"502\"\n");
        let torn = format!("{stable}Sink #10\n    Properties:\n        object.serial = \"500\"\n        object.serial = \"501\"\n");
        let streams = observe_pulse_tracks(&mut |tool, args| match (tool, args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(original.clone()),
            ("pactl", ["list", "sinks"]) => Some(stable.clone()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            _ => panic!("unexpected synthetic observation {tool} {args:?}"),
        }, None).unwrap();
        let latest = w37_live_game(&streams);
        let group = steam_cohort(42, latest).expect("same live game and process, distinct routes");
        assert_eq!(group.iter().map(|row| row.stream_id.as_str()).collect::<Vec<_>>(), ["41", "42"]);

        for (change, kind, expected_args, updated) in [
            (TrackChange::Volume(45), BindingKind::Steam(42),
                ["set-sink-input-volume", "41", "29491"], w37_secure_game_track(41, 74, 19, 45)),
            (TrackChange::Mute { was: false, set: true }, BindingKind::Mixer,
                ["set-sink-input-mute", "41", "1"], picked.replace("Mute: no\n", "Mute: yes\n")),
        ] {
            let binding = select_bound(kind, latest, group[0]).expect("exact selected input");
            let intent = Intent {
                binding, visit: Arc::new(AtomicBool::new(true)),
                gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change,
            };
            let after = format!("{updated}{sibling}");
            for (label, bad_before, bad_after, switched, accepted, expected_writes) in [
                ("unique stable selected route", false, false, false, true, 1),
                ("both preflight inventories contested", true, false, false, false, 0),
                ("input moved between inventories", false, false, true, false, 0),
                ("both readback inventories contested", false, true, false, false, 1),
            ] {
                let (mut inputs, mut sinks, mut writes) = (0, 0, 0);
                let result = execute_pulse(&intent, 80, || true, |tool, args| match (tool, args) {
                    ("pactl", ["info"]) => Some(W15_INFO.into()),
                    ("pactl", ["list", "sink-inputs"]) => {
                        inputs += 1;
                        Some(if writes != 0 { after.clone() }
                            else if switched && inputs == 2 { switched_route.clone() }
                            else { original.clone() })
                    }
                    ("pactl", ["list", "sinks"]) => {
                        sinks += 1;
                        Some(if (writes == 0 && bad_before) || (writes != 0 && bad_after) {
                            torn.clone()
                        } else {
                            stable.clone()
                        })
                    }
                    ("pactl", ["set-sink-input-volume" | "set-sink-input-mute", ..]) => {
                        writes += 1;
                        assert_eq!(args, expected_args.as_slice(), "{label}");
                        assert_eq!((inputs, sinks, writes), (2, 2, 1), "{label}");
                        Some(String::new())
                    }
                    ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                    _ => panic!("unexpected synthetic command {tool} {args:?}"),
                });
                assert_eq!((result, writes), (accepted, expected_writes), "{label}");
                if expected_writes == 0 {
                    assert_eq!((inputs, sinks), (2, 2), "{label}");
                } else {
                    assert_eq!((inputs, sinks), (4, 4), "{label}");
                }
            }
        }
    }

    #[test]
    fn w43_mute_readback_never_uses_a_retired_same_game_input() {
        let twin = w15_stream(42, 75, 19, Some(62), "no");
        let unmuted = format!("{}{twin}", w15_stream(41, 74, 19, Some(38), "no"));
        let muted = format!("{}{twin}", w15_stream(41, 74, 19, Some(38), "yes"));
        let recycled = format!("{}{twin}", w15_stream(41, 81, 19, Some(38), "yes"));
        let intent = w15_intent(&unmuted, TrackChange::Mute { was: false, set: true });

        for (last, parked, success) in [(&muted, false, true), (&recycled, false, false), (&muted, true, false)] {
            let queued = intent.clone();
            // Each case gets its own visit; closing the drawer after the real
            // simulated write stops the old callback without unmuting a track.
            let visit = Arc::new(AtomicBool::new(true));
            let queued = Intent { visit: Arc::clone(&visit), ..queued };
            let mut reads = 0;
            let mut writes = 0;
            let accepted = execute_pulse(&queued, 80, || true, |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                ("pactl", ["list", "sink-inputs"]) => {
                    reads += 1;
                    Some(match reads {
                        1 | 2 => unmuted.clone(),
                        3 => {
                            if parked { visit.store(false, Ordering::Release); }
                            muted.clone()
                        }
                        4 => last.to_string(),
                        _ => panic!("unexpected readback retry"),
                    })
                }
                ("pactl", ["set-sink-input-mute", "41", "1"]) => {
                    assert_eq!(reads, 2);
                    writes += 1;
                    Some(String::new())
                }
                _ => panic!("unexpected fake call {tool} {args:?}"),
            });
            assert_eq!((accepted, reads, writes), (success, 4, 1));
        }
    }

    fn w36_stereo(serial: u64, left: u32, right: u32) -> String {
        let percent = |gain: u32| (u64::from(gain) * 100 + 32768) / 65536;
        w15_stream(41, serial, 19, None, "no").replace(
            "Properties:",
            &format!("Channel Map: front-left,front-right\nVolume: front-left: {left} / {}% / -1 dB,\n        front-right: {right} / {}% / -1 dB\nProperties:",
                percent(left), percent(right)),
        )
    }

    #[test]
    fn w36_worker_preserves_channel_balance_and_needs_exact_readback() {
        let input = w36_stereo(74, 16384, 49152);
        let exact = w36_stereo(74, 19661, 58983);
        let flat = w36_stereo(74, 39322, 39322);
        let capped = w36_stereo(74, 17476, 52428);
        let capped_one_unit_off = w36_stereo(74, 17477, 52428);
        let reordered = exact.replace("front-left,front-right", "front-right,front-left");
        let unmapped = input.replace("Channel Map: front-left,front-right\n", "");
        let observed = |raw| parse_pulse_stream_sample(raw).streams[0].observed_pulse_volume();
        assert_eq!(observed(&input), Some(50));
        assert_eq!(observed(&exact), Some(60));
        assert_eq!(observed(&flat), Some(60)); // Same average does not certify either side.
        assert_eq!(observed(&capped), Some(53));
        assert_eq!(observed(&capped_one_unit_off), Some(53)); // Same label is not an exact receipt.
        assert_eq!(observed(&unmapped), None);

        for (before, after, request, cap, expected_native, expected_reads, success) in [
            (&input, Some(&exact), 60, 100, Some(("19661", "58983")), 4, true),
            (&input, Some(&flat), 60, 100, Some(("19661", "58983")), 4, false),
            (&input, Some(&reordered), 60, 100, Some(("19661", "58983")), 4, false),
            (&input, Some(&capped), 100, 80, Some(("17476", "52428")), 4, true),
            (&input, Some(&capped_one_unit_off), 100, 80, Some(("17476", "52428")), 4, false),
            (&input, None, 60, 100, Some(("19661", "58983")), 2, false),
            (&unmapped, Some(&exact), 60, 100, None, 2, false),
        ] {
            let intent = w15_intent(&input, TrackChange::Volume(request));
            let mut reads = 0;
            let mut writes = 0;
            let result = execute_pulse(&intent, cap, || true, |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                ("pactl", ["list", "sink-inputs"]) => {
                    reads += 1;
                    if writes == 0 { Some(before.to_string()) } else { after.cloned() }
                }
                ("pactl", ["set-sink-input-volume", "41", left, right]) => {
                    writes += 1;
                    assert_eq!(Some((*left, *right)), expected_native);
                    after.map(|_| String::new())
                }
                _ => panic!("unexpected fake call {tool} {args:?}"),
            });
            assert_eq!((result, reads, writes), (success, expected_reads, usize::from(expected_native.is_some())));
        }
    }

    fn w37_secure_game_track(id: u32, serial: u64, pid: u32, gain: u8) -> String {
        format!("{}\t\tpipewire.sec.pid = \"{pid}\"\n", w15_stream(id, serial, pid, Some(gain), "no"))
    }

    fn w37_live_game(streams: &[AppAudioStream]) -> Publication<'_> {
        Publication { owner: Some(w15_owner()), streams, backend: StreamBackend::ObservedPulseSinkInput }
    }

    #[test]
    fn w52_mixer_game_probe_reserves_one_birth_without_truncating_inventory() {
        let prefix: String = (100..116).map(|pid| w33_track(pid, Some(u64::from(pid)), pid, Some(pid), 23)).collect();
        let first = w37_secure_game_track(41, 74, 19, 38);
        let second = w37_secure_game_track(42, 75, 19, 62);
        let read = |raw: &str, scope: AudioScope, birth: Option<u64>| {
            let mut probes = Vec::new();
            let rows = observe_pulse_tracks(&mut |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(raw.to_owned()),
                ("/usr/bin/cat", [path]) => {
                    probes.push(path.to_string());
                    (*path == "/proc/19/stat").then(|| birth.map(|b| w15_start(19, b))).flatten()
                }
                _ => panic!("unexpected synthetic probe"),
            }, Some(PulsePriority::Playing(scope))).unwrap();
            assert_eq!(probes.len(), 16, "failed probes also consume the budget");
            assert_eq!(probes.iter().collect::<BTreeSet<_>>().len(), 16);
            rows
        };
        let tail = format!("{prefix}{first}");
        let single = read(&tail, w15_owner(), Some(732));
        assert_eq!(single.len(), 17);
        let binding = select(Some(42), w37_live_game(&single)).unwrap();
        for raw in [format!("{first}{prefix}{second}"), format!("{prefix}{second}{first}")] {
            let many = read(&raw, w15_owner(), Some(732));
            assert_eq!(many.len(), 18);
            assert_eq!(steam_cohort(42, w37_live_game(&many)).unwrap().len(), 2);
            assert_eq!(binding.verified_stream(w37_live_game(&many)).unwrap().stream_id, "41");
            let sibling = many.iter().find(|row| row.stream_id == "42").unwrap();
            let other = select_stream(Some(42), w37_live_game(&many), sibling).unwrap();
            assert!(other.verified_stream(w37_live_game(&single)).is_none());
        }
        for rows in [
            read(&tail, w15_owner(), None),
            read(&tail, w15_owner(), Some(900)),
            read(&tail, AudioScope { playing_revision: 0, ..w15_owner() }, Some(732)),
            read(&format!("{tail}{}", w37_secure_game_track(42, 74, 19, 62)), w15_owner(), Some(732)),
            read(&format!("{tail}{}", w37_secure_game_track(42, 75, 20, 62)), w15_owner(), Some(732)),
        ] {
            assert!(binding.verified_stream(w37_live_game(&rows)).is_none());
        }
    }

    struct SyntheticLaunch(Option<SteamLaunch>);

    impl SyntheticLaunch {
        fn new(launch: SteamLaunch) -> Self {
            Self(SYNTHETIC_LAUNCH.with(|slot| slot.replace(Some(launch))))
        }
    }

    impl Drop for SyntheticLaunch {
        fn drop(&mut self) {
            SYNTHETIC_LAUNCH.with(|slot| slot.set(self.0));
        }
    }

    fn w52_observed_launch() -> SteamLaunch {
        SteamLaunch { scope: w15_owner(), app: 42, process: (19, 732) }
    }

    struct SyntheticMultiWitness(Vec<SteamLaunch>);
    impl SyntheticMultiWitness {
        fn new(launches:Vec<SteamLaunch>)->Self{
            Self(SYNTHETIC_MULTI_LAUNCHES.with(|slot|std::mem::replace(&mut *slot.borrow_mut(),launches)))
        }
    }
    impl Drop for SyntheticMultiWitness{
        fn drop(&mut self){SYNTHETIC_MULTI_LAUNCHES.with(|slot|*slot.borrow_mut()=std::mem::take(&mut self.0));}
    }

    #[test]
    fn w52_qam_multi_game_only_actual_full_launch_cohort_can_write_and_recheck() {
        let first=w37_secure_game_track(41,74,19,38).replace("Mute: no","Mute: yes");
        let second=w37_secure_game_track(42,75,20,21);
        let other=w37_secure_game_track(43,76,20,64).replace("steam.app_id = \"42\"","steam.app_id = \"99\"");
        let raw=format!("{first}{second}{other}");
        let streams=w33_observed(&raw);
        let latest=w37_live_game(&streams);
        assert!(steam_cohort(42,latest).is_none(),"old raw different-process selector never grants a group");
        let (tracks,cohort)=steam_multi_candidates(42,latest).unwrap();
        assert_eq!(tracks.iter().map(|row|row.stream_id.as_str()).collect::<Vec<_>>(),["41","42"]);
        assert!(tracks.iter().all(|row|row.app_name=="Twin"));
        assert_eq!(cohort.launches.iter().map(|launch|launch.process).collect::<Vec<_>>(),[(19,732),(20,733)]);
        let mut selected=select_bound_cohort(BindingKind::Steam(42),latest,tracks[1],Some(cohort.clone())).unwrap();
        assert!(!selected.current_launch_verified());
        let _one=SyntheticLaunch::new(w52_observed_launch());
        assert!(!selected.current_launch_verified(),"only one managed birth cannot admit the other");
        let now=Instant::now();
        let mut proof=MultiLaunchReadback::default();
        proof.observe(cohort.clone(),now,&egui::Context::default());
        assert!(proof.read(&cohort,now).is_none());
        let _both=SyntheticMultiWitness::new(cohort.launches.clone());
        let refreshed=now+STEAM_LAUNCH_DISPLAY_FRESH+Duration::from_millis(1);
        proof.observe(cohort.clone(),refreshed,&egui::Context::default());
        selected.multi_observation=proof.read(&cohort,refreshed);
        assert!(selected.cached_launch_verified(refreshed));
        assert!(!selected.cached_launch_verified(refreshed+STEAM_LAUNCH_DISPLAY_FRESH));
        // This cohort test requests an explicit absolute 26% on selected
        // stream 42, rather than replaying a relative nudge against the
        // current gain. Use its actual initial 21%, unmuted readback so the
        // production mute fence applies and changed membership alone is
        // still the reason for withdrawing the later expanded-cohort edit.
        assert_eq!(tracks[1].observed_pulse_volume(), Some(21));
        assert_eq!(tracks[1].observed_pulse_mute(), Some(false));
        let intent=Intent{binding:selected.clone(),visit:Arc::new(AtomicBool::new(true)),
            owner_lease:None, write_evidence: None, gain_basis:Some(GainBasis { painted:21, mute:Some(false), relative:false }),
            visible_lease:None,change:TrackChange::Volume(26)};
        assert_eq!(intent.authorize(latest),Some(("42",TrackChange::Volume(26))));
        let reordered=w33_observed(&format!("{other}{second}{first}"));
        let reordered=w37_live_game(&reordered);
        assert_eq!(intent.authorize(reordered),Some(("42",TrackChange::Volume(26))));
        assert_eq!(steam_multi_candidates(42,reordered).unwrap().1.as_ref(),cohort.as_ref());
        let changed_gain=w33_observed(&format!("{first}{}{other}",w37_secure_game_track(42,75,20,73)));
        assert_eq!(intent.authorize(w37_live_game(&changed_gain)),Some(("42",TrackChange::Volume(26))),
            "an absolute proposal survives a gain-only change in the exact cohort");
        let muted=second.replace("Mute: no","Mute: yes");
        let changed_mute=w33_observed(&format!("{first}{muted}{other}"));
        assert!(intent.authorize(w37_live_game(&changed_mute)).is_none(),
            "a new mute observation retires the absolute proposal");
        let mut current=raw.clone();
        let mut writes=0;
        let mut probes=BTreeMap::new();
        assert!(execute_pulse(&intent,100,||true,|tool,args|match(tool,args){
            ("pactl",["info"])=>Some(W15_INFO.into()),
            ("pactl",["list","sinks"])=>Some(W15_SINK.into()),
            ("pactl",["list","sink-inputs"])=>Some(current.clone()),
            ("/usr/bin/cat",["/proc/19/stat"])=>{*probes.entry(19).or_insert(0)+=1;Some(w15_start(19,732))},
            ("/usr/bin/cat",["/proc/20/stat"])=>{*probes.entry(20).or_insert(0)+=1;Some(w15_start(20,733))},
            ("pactl",["set-sink-input-volume","42",gain])=>{
                assert_eq!(*gain,"17039");writes+=1;
                current=format!("{first}{}{other}",w37_secure_game_track(42,75,20,26));
                Some(String::new())
            }
            _=>panic!("unexpected command {tool} {args:?}"),
        }));
        assert_eq!(writes,1);assert_eq!(probes,BTreeMap::from([(19,4),(20,4)]));
        // A sibling's birth changes only at the final pre-command check.
        // Even the separately verified selected PID must not issue a write
        // for the retired complete cohort.
        let mut sibling_probes=0;
        assert!(!execute_pulse(&intent,100,||true,|tool,args| match(tool,args){
            ("pactl",["info"])=>Some(W15_INFO.into()),
            ("pactl",["list","sinks"])=>Some(W15_SINK.into()),
            ("pactl",["list","sink-inputs"])=>Some(raw.clone()),
            ("/usr/bin/cat",["/proc/19/stat"])=>{
                sibling_probes+=1;
                Some(w15_start(19,if sibling_probes==1{732}else{999}))
            }
            ("/usr/bin/cat",["/proc/20/stat"])=>Some(w15_start(20,733)),
            _=>panic!("stale sibling must never write: {tool} {args:?}"),
        }));
        assert_eq!(sibling_probes,2);
        let new=w37_secure_game_track(44,77,19,51);
        let expanded=w33_observed(&format!("{current}{new}"));
        let expanded=w37_live_game(&expanded);
        assert!(intent.authorize(expanded).is_none(),"member changes revoke the exact old gesture");
        let (expanded_tracks,expanded_cohort)=steam_multi_candidates(42,expanded).unwrap();
        let old_muted=expanded_tracks.iter().find(|row|row.stream_id=="41").unwrap();
        let new_unmuted=expanded_tracks.iter().find(|row|row.stream_id=="44").unwrap();
        assert_eq!(old_muted.observed_pulse_mute(),Some(true));
        assert_eq!(new_unmuted.observed_pulse_mute(),Some(false));
        assert!(dedicated_mute_confirmed(old_muted,expanded.backend,select_bound_cohort(
            BindingKind::Steam(42),expanded,old_muted,Some(expanded_cohort.clone())).as_ref()));
        assert!(!dedicated_mute_confirmed(new_unmuted,expanded.backend,select_bound_cohort(
            BindingKind::Steam(42),expanded,new_unmuted,Some(expanded_cohort.clone())).as_ref()));
        let old_generation=proof.generation;
        let old_observation=proof.read(&cohort,refreshed).unwrap();
        proof.select(Some(expanded_cohort.clone()));
        proof.accept(old_generation,old_observation,refreshed);
        assert!(proof.read(&expanded_cohort,refreshed).is_none(),"late old group proof cannot re-arm new membership");
        let mut swapped=raw.clone();
        swapped=swapped.replace("object.serial = \"75\"","object.serial = \"997\"");
        let swapped=w33_observed(&swapped);
        assert!(intent.authorize(w37_live_game(&swapped)).is_none());
        let changed=Publication{owner:Some(AudioScope{login:6,..w15_owner()}),..latest};
        assert!(intent.authorize(changed).is_none());
    }

    #[test]
    fn w52_qam_multi_game_probes_reserve_full_set_within_original_budget() {
        let prefix:String=(100..116).map(|pid|w33_track(pid,Some(u64::from(pid)),pid,Some(pid),23)).collect();
        let a=w37_secure_game_track(41,74,19,38);
        let b=w37_secure_game_track(42,75,20,21);
        let mut probes=Vec::new();
        let raw=format!("{prefix}{b}{a}");
        let streams=observe_pulse_tracks(&mut |tool,args| match(tool,args){
            ("pactl",["info"])=>Some(W15_INFO.into()),
            ("pactl",["list","sinks"])=>Some(W15_SINK.into()),
            ("pactl",["list","sink-inputs"])=>Some(raw.clone()),
            ("/usr/bin/cat",[path])=>{
                probes.push(path.to_string());
                match *path{"/proc/19/stat"=>Some(w15_start(19,732)),"/proc/20/stat"=>Some(w15_start(20,733)),_=>None}
            }
            _=>panic!("unrecognized synthetic probe"),
        },Some(PulsePriority::Playing(w15_owner()))).unwrap();
        assert_eq!(streams.len(),18);
        assert_eq!(probes.len(),MAX_MULTI_PROCESSES);
        assert_eq!(probes.iter().collect::<BTreeSet<_>>().len(),MAX_MULTI_PROCESSES);
        assert_eq!(probes[..2].iter().map(String::as_str).collect::<Vec<_>>(),["/proc/19/stat","/proc/20/stat"]);
        assert!(steam_cohort(42,w37_live_game(&streams)).is_none());
        assert!(steam_multi_candidates(42,w37_live_game(&streams)).is_some());
    }

    #[test]
    fn w52_qam_multi_game_real_gate_retains_track_focus_but_retires_membership() {
        let a=w37_secure_game_track(41,74,19,38);
        let b=w37_secure_game_track(42,75,20,21);
        let streams=w33_observed(&format!("{b}{a}"));
        let latest=w37_live_game(&streams);
        let (tracks,cohort)=steam_multi_candidates(42,latest).unwrap();
        let selected=select_bound_cohort(BindingKind::Steam(42),latest,tracks[1],Some(cohort.clone())).unwrap();
        let _both=SyntheticMultiWitness::new(cohort.launches.clone());
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(900.0,1080.0));
        let mut focus=Focus::default();
        let mut gate=Gate::default();
        let theme=Theme::default();
        let mut paint=|publication:Publication<'_>,delta| {
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                focus.current=Some(selected.row_id());focus.begin(ui,None,false);
                let mut rows=DrawerRows{ui,theme:&theme,focus:&mut focus,clip:screen,
                    span:Rangef::new(140.0,720.0),y:90.0,s:1.0,active:true,place:Place::Page,open_style:true};
                result=gate.draw_live_game(&mut rows,Step{item:Some(selected.row_id()),delta},42,
                    Some(publication),true,false);
                rows.focus.end(&[selected.row_id()],selected.row_id());
            });
            textures.finish(&mut out);
            result
        };
        assert!(paint(latest,0).is_none());
        let sent=paint(latest,1).expect("proved second process, actual focused gain row");
        assert_eq!(sent.authorize(latest),Some(("42",TrackChange::Volume(26))));
        let back=w33_observed(&format!("{a}{b}"));
        let back=w37_live_game(&back);
        assert!(paint(back,0).is_none());
        assert!(sent.active());
        let expanded=w33_observed(&format!("{a}{b}{}",w37_secure_game_track(44,77,19,51)));
        let expanded=w37_live_game(&expanded);
        assert!(paint(expanded,1).is_none(),"stale step on changed inventory does not write");
        assert!(!sent.active());
        assert_eq!(paint(expanded,1).unwrap().authorize(expanded),Some(("42",TrackChange::Volume(26))));
    }

    #[test]
    fn w52_dedicated_volume_requires_current_native_launch_and_rechecks_at_write() {
        let raw = w37_secure_game_track(41, 74, 19, 38);
        let streams = w33_observed(&raw);
        let latest = w37_live_game(&streams);
        let binding = select(Some(42), latest).expect("exact Pulse track, not a launch proof");
        let intent = Intent {
            binding: binding.clone(), visit: Arc::new(AtomicBool::new(true)),
            gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change: TrackChange::Volume(45),
        };
        let now = Instant::now();
        let mut readback = SteamLaunchReadback::default();
        assert!(!readback.permits(&binding, now));
        assert!(intent.authorize(latest).is_none());
        assert!(select_stream(None, latest, &streams[0]).is_some(),
            "explicit mixer inventory does not need a Steam launch ticket");

        let proven = w52_observed_launch();
        for unproven in [
            SteamLaunch { process: (19, 731), ..proven }, // same PID, old process
            SteamLaunch { process: (20, 732), ..proven },
            SteamLaunch { scope: AudioScope { playing_revision: 9, ..proven.scope }, ..proven },
            SteamLaunch { scope: AudioScope { login: 6, ..proven.scope }, ..proven },
        ] {
            let _witness = SyntheticLaunch::new(unproven);
            assert!(intent.authorize(latest).is_none());
        }
        let witness = SyntheticLaunch::new(proven);
        let fresh_at = now + STEAM_LAUNCH_DISPLAY_FRESH;
        assert!(readback.permits(&binding, fresh_at));
        assert_eq!(intent.authorize(latest), Some(("41", TrackChange::Volume(45))));

        // Even a still warm presentation can never authorize a retired
        // launch. Simulate revocation while the worker refreshes Pulse.
        let mut witness = Some(witness);
        let mut sink_lists = 0;
        assert!(!execute_pulse(&intent, 100, || true, |tool, args| match (tool, args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => {
                sink_lists += 1;
                if sink_lists == 2 { drop(witness.take()); }
                Some(raw.clone())
            }
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            _ => panic!("retired launch must not execute {tool} {args:?}"),
        }));
        assert_eq!(sink_lists, 2);
        assert!(witness.is_none());
        assert!(intent.authorize(latest).is_none());
        assert!(!readback.permits(&binding, fresh_at + STEAM_LAUNCH_DISPLAY_FRESH));
    }

    #[test]
    fn w52_volume_ticket_ui_cache_exact_scope_birth_and_timeout() {
        let raw = w37_secure_game_track(41, 74, 19, 38);
        let streams = w33_observed(&raw);
        let latest = w37_live_game(&streams);
        let mut binding = select(Some(42), latest).unwrap();
        let now = Instant::now();
        let launch = binding.steam_launch().unwrap();
        let observation = LaunchObservation { launch, sampled_at: now, verified: true };
        let intent = |binding: Binding| Intent {
            binding, visit: Arc::new(AtomicBool::new(true)), gain_basis: None, owner_lease: None, write_evidence: None,
            visible_lease: None, change: TrackChange::Volume(45),
        };
        assert!(intent(binding.clone()).authorize_cached_at(latest, now).is_none());
        binding.launch_observation = Some(observation);
        let accepted = intent(binding.clone());
        // This is the real production admission path, not the synchronous
        // synthetic live verifier used by older worker tests.
        assert_eq!(accepted.authorize_cached_at(latest, now), Some(("41", TrackChange::Volume(45))));
        assert!(accepted.authorize_cached_at(latest, now + STEAM_LAUNCH_DISPLAY_FRESH).is_none());
        assert!(accepted.authorize_cached_at(latest, now - Duration::from_millis(1)).is_none());
        for other in [
            SteamLaunch { process: (19, 731), ..launch },
            SteamLaunch { process: (20, 732), ..launch },
            SteamLaunch { scope: AudioScope { playing_revision: 9, ..launch.scope }, ..launch },
            SteamLaunch { scope: AudioScope { login: 6, ..launch.scope }, ..launch },
            SteamLaunch { scope: AudioScope { account: 88, ..launch.scope }, ..launch },
        ] {
            binding.launch_observation = Some(LaunchObservation { launch: other, ..observation });
            assert!(intent(binding.clone()).authorize_cached_at(latest, now).is_none());
        }
        binding.launch_observation = Some(LaunchObservation { verified: false, ..observation });
        assert!(intent(binding).authorize_cached_at(latest, now).is_none());
        accepted.visit.store(false, Ordering::Release);
        assert!(accepted.authorize_cached_at(latest, now).is_none());
    }

    #[test]
    fn w52_volume_ticket_delayed_probe_cannot_revive_a_retired_visit() {
        let launch = w52_observed_launch();
        let now = Instant::now();
        let verified = LaunchObservation { launch, sampled_at: now, verified: true };
        let mut cache = SteamLaunchReadback::default();
        cache.select(Some(launch));
        let first = cache.generation;
        cache.accept(first, verified, now);
        assert!(cache.read(launch, now).is_some());
        let other = SteamLaunch { scope: AudioScope { playing_revision: 23, ..launch.scope }, ..launch };
        cache.select(Some(other));
        cache.accept(first, verified, now);
        assert!(cache.read(other, now).is_none() && cache.read(launch, now).is_none());
        // Even a later return to byte-identical scope cannot consume the
        // result of an earlier retired request.
        cache.clear();
        cache.select(Some(launch));
        cache.accept(first, verified, now);
        assert!(cache.read(launch, now).is_none());
        let current = cache.generation;
        cache.accept(current, verified, now + STEAM_LAUNCH_DISPLAY_FRESH);
        assert!(cache.read(launch, now + STEAM_LAUNCH_DISPLAY_FRESH).is_none());
        let refreshed = LaunchObservation { sampled_at: now + STEAM_LAUNCH_DISPLAY_FRESH, ..verified };
        cache.accept(current, refreshed, refreshed.sampled_at);
        assert!(cache.read(launch, refreshed.sampled_at).is_some());
        cache.accept(current, LaunchObservation { verified: false, ..refreshed }, refreshed.sampled_at);
        assert!(cache.read(launch, refreshed.sampled_at).is_none());
    }

    #[test]
    fn w52_unproven_early_track_is_not_retired_into_its_real_launch() {
        let raw = w37_secure_game_track(41, 74, 19, 38);
        let streams = w33_observed(&raw);
        let old = w37_live_game(&streams);
        let next_scope = AudioScope { playing_revision: 9, ..w15_owner() };
        let next = Publication { owner: Some(next_scope), ..old };
        let old_id = select(Some(42), old).unwrap().row_id();
        let next_id = select(Some(42), next).unwrap().row_id();
        let mut gate = Gate::default();
        let mut focus = Focus::default();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        focus.current = Some(old_id);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), old, 1, vec![]).is_none());
        assert!(gate.current_track().is_none());
        let _witness = SyntheticLaunch::new(SteamLaunch { scope: next_scope, ..w52_observed_launch() });
        focus.current = Some(next_id);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), next, 0, vec![]).is_none());
        focus.current = Some(next_id);
        let sent = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), next, 1, vec![])
            .expect("the new generation independently confirms the early Pulse track");
        assert_eq!(sent.authorize(next), Some(("41", TrackChange::Volume(43))));
    }

    #[test]
    fn w52_dedicated_muted_cohort_paints_only_the_confirmed_stream_with_its_gain() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let first = w37_secure_game_track(41, 74, 19, 80).replace("Mute: no", "Mute: yes");
        let second = w37_secure_game_track(42, 75, 19, 21).replace("Mute: no", "Mute: unknown");
        let mut streams = w33_observed(&format!("{second}{first}"));
        streams.iter_mut().find(|row| row.stream_id == "42").unwrap().muted = true;
        let initial = w37_live_game(&streams);
        let tracks = steam_cohort(42, initial).unwrap();
        assert_eq!(tracks[0].app_name, tracks[1].app_name);
        let name = numbered_track_label(Some(super::super::t!("Per-app volume")), &tracks[0].app_name, 1, 2);
        let hint = format!("{} · {} · {name}", super::super::t!("Muted"),
            super::super::t!("Use the mixer to unmute."));
        let selected = select_bound(BindingKind::Steam(42), initial, tracks[0]).unwrap().row_id();

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        assert!(super::super::is_steam_skin(&ctx));
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 960.0));
        let mut focus = Focus::default();
        let mut gate = Gate::default();

        fn visible_text(shape: &egui::Shape, clip: Rect, result: &mut Vec<(String, String, Rect)>) {
            match shape {
                egui::Shape::Text(text) => {
                    let bounds = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    if bounds.is_positive() && clip.contains_rect(bounds) {
                        let shown: String = text.galley.rows.iter()
                            .flat_map(|row| row.row.glyphs.iter().map(|glyph| glyph.chr)).collect();
                        result.push((text.galley.text().to_owned(), shown, bounds));
                    }
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes { visible_text(shape, clip, result); }
                }
                _ => {}
            }
        }

        let mut frame = |latest: Publication<'_>, delta: i32| {
            let mut intent = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(selected);
                focus.begin(ui, None, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(160.0, 620.0), y: 90.0, s: 1.0,
                    active: true, place: Place::Page, open_style: true };
                intent = gate.draw(&mut rows, Step { item: Some(selected), delta }, Some(42),
                    Some(latest), true, false);
                rows.focus.end(&[selected], selected);
            });
            textures.finish(&mut output);
            let rects = [41, 42].map(|id| {
                let row = &gate.group_rows[&id];
                assert!(row.mute_rect.is_none(), "dedicated status has no interactive mute row");
                row.gain_rect.expect("original gain still actionable")
            });
            let mut painted = Vec::new();
            for shape in &output.shapes {
                visible_text(&shape.shape, screen.intersect(shape.clip_rect), &mut painted);
            }
            (intent, rects, painted)
        };

        let (neutral, rects, text) = frame(initial, 0);
        assert!(neutral.is_none());
        assert!(text.iter().any(|(label, shown, _)| label == "80%" && shown == "80%"));
        assert!(text.iter().any(|(label, shown, _)| label == "21%" && shown == "21%"));
        let note = text.iter().find(|(label, shown, _)| label == &hint
            && shown.starts_with(super::super::t!("Muted"))).expect("visible same-track status");
        assert!(note.2.top() >= rects[0].bottom() && note.2.bottom() <= rects[1].top());
        let muted_icons: Vec<_> = text.iter().filter(|(job, shown, _)| {
            job == icons::SPEAKER_X && shown == icons::SPEAKER_X
        }).collect();
        assert_eq!(muted_icons.len(), 1, "unknown twin is not evidence of a second mute");
        assert!(muted_icons[0].2.top() >= rects[0].bottom() && muted_icons[0].2.bottom() <= rects[1].top());

        let change = frame(initial, 1).0.expect("the mute readout does not remove gain authority");
        assert_eq!(change.authorize(initial), Some(("41", TrackChange::Volume(85))));

        let unverified = w33_observed(&format!("{}{}", first.replace("Mute: yes", "Mute: unknown"), second));
        let (neutral, _, text) = frame(w37_live_game(&unverified), 0);
        assert!(neutral.is_none());
        assert!(!text.iter().any(|(label, _, _)| label == &hint || label == icons::SPEAKER_X),
            "a later unknown observation must retire the read-only indication");
        assert!(text.iter().any(|(label, shown, _)| label == "80%" && shown == "80%"));
    }

    #[test]
    fn w52_mixer_back_after_mute_revokes_the_receipt_and_reveals_only_the_opener() {
        let raw = format!("{}{}", w33_track(41, Some(74), 19, Some(19), 38),
            w33_track(42, Some(75), 20, Some(20), 21));
        let streams = w33_observed(&raw);
        let p = w33_publication(&streams);
        let muted = select_stream(None, p, &streams[1]).unwrap();
        let mute_id = qa_id(&format!("{}:mute", muted.row_key()));
        let opener = qa_id("audio-mixer");
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut mixer = Mixer::default();
        let mut section = super::super::SectionState::default();
        section.focus.current = Some(mute_id);
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800., 800.));
        let mut receipt = None;
        for n in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                section.focus.begin_drawer(ui, None, n == 1, |_| false, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut section.focus, clip: screen,
                    span: Rangef::new(120., 640.), y: 70., s: 1., active: true, place: Place::Page, open_style: true };
                receipt = mixer.draw(&mut rows, Step { item: Some(mute_id), delta: 0 }, Some(p), true, false);
                rows.focus.end(&[mute_id], mute_id);
            });
            textures.finish(&mut out);
        }
        let receipt = receipt.unwrap();
        assert_eq!(receipt.authorize(p), Some(("42", TrackChange::Mute { was: false, set: true })));
        // Simulate the immediate B on the same app, before the worker confirms.
        section.focus.by_pointer = true;
        section.steam_manual_row = Some(mute_id);
        section.scroll.pos = 1000.;
        section.scroll.target = 1000.;
        mixer.reset(); // Panel::dismiss_mixer revokes the exact child before focus returns.
        restore_mixer_parent(&mut section, opener);
        assert!(!receipt.active() && receipt.authorize(p).is_none());
        assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
        for n in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let clip = Rect::from_min_size(egui::pos2(60., 60.), vec2(560., 160.));
                ui.set_clip_rect(clip);
                section.focus.begin_drawer(ui, None, true, |_| false, false);
                let rect = Rect::from_min_size(egui::pos2(90., clip.top() + 640. - section.scroll.pos),
                    vec2(420., 48.));
                let hit = section.focus.item(ui, opener, rect, clip, Place::Page);
                assert_eq!(section.focus.current, Some(opener));
                assert_eq!(hit.activated, n == 2, "a hidden/restoring opener can never toggle on the first A");
                section.focus.end(&[opener], opener);
                section.reveal_steam_row(clip, 1400., 1., false, None);
                section.scroll.pos = section.scroll.target;
                if n == 0 { assert!(section.scroll.pos < 1000., "B brings the actual opener back into view"); }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_game_gain_navigation_reveals_the_nineteenth_exact_track_without_a_hidden_write() {
        use crate::bigpicture::focus::{Dir, Scroller};
        let _launch = SyntheticLaunch::new(w52_observed_launch());
        // The foreign application has the same displayed name, not the live game's ticket.
        let foreign = w33_track(80, Some(300), 20, Some(20), 77);
        let raw: String = (41..60).rev()
            .map(|id| w37_secure_game_track(id, 190 + u64::from(id), 19, 38)).collect();
        let streams = w33_observed(&format!("{foreign}{raw}"));
        let latest = w37_live_game(&streams);
        let ids: Vec<_> = steam_cohort(42, latest).unwrap().into_iter()
            .map(|s| select_bound(BindingKind::Steam(42), latest, s).unwrap().row_id()).collect();
        assert_eq!(ids.len(), 19);
        let foreign = streams.iter().find(|s| s.stream_id == "80").unwrap();
        assert!(!game_candidate(foreign, 42));
        let alien = select_stream(None, latest, foreign).unwrap().row_id();
        let tail = ids[18];
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            let clip = Rect::from_min_size(egui::pos2(25., 40.), vec2(500. * scale, 120. * scale));
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut gate = Gate::default();
            let theme = Theme::default();
            focus.current = Some(ids[0]);
            for n in 0_usize..=20 {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000., 800.))),
                    ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    let prev = focus.current;
                    let down = (1..19).contains(&n).then_some(Dir::Down);
                    focus.begin_drawer(ui, down, false, |_| false, false);
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip,
                        span: Rangef::new(clip.left() + 20., clip.right() - 20.),
                        y: clip.top() - scroll.pos, s: scale, active: true, place: Place::Page, open_style: true };
                    // The simultaneous horizontal step on the incoming, offscreen tail isn't authority.
                    let step = Step { item: prev, delta: if n == 18 || n == 20 { 1 } else { 0 } };
                    let intent = gate.draw_live_game(&mut rows, step, 42, Some(latest), true, false);
                    assert!(rows.focus.exists(tail), "the exact tail participates in navigation before it is visible");
                    assert!(!rows.focus.exists(alien));
                    if n == 0 {
                        assert!(gate.group_rows[&59].gain_rect.is_none());
                        assert!(rows.ui.ctx().read_response(tail).is_none());
                    }
                    assert_eq!(rows.focus.current, Some(ids[n.min(18)]));
                    assert!(!rows.focus.end(&ids[..1], ids[0]));
                    if n == 20 {
                        let receipt = intent.expect("a fresh step after exact tail is fully revealed");
                        assert_eq!(receipt.authorize(latest), Some(("59", TrackChange::Volume(43))));
                        assert!(rows.clip.contains_rect(gate.group_rows[&59].gain_rect.unwrap()));
                    } else {
                        assert!(intent.is_none(), "navigation, scroll and settle never adjust a gain");
                    }
                    let content = rows.y - clip.top() + scroll.pos;
                    scroll.follow_drawer(rows.focus, clip, false);
                    scroll.clamp(content, clip.height());
                    scroll.step(rows.ui);
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w37_same_secure_game_birth_multiple_tracks_are_independent_and_focus_is_stable() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let one = w37_secure_game_track(41, 74, 19, 38).replace("Mute: no", "Mute: yes");
        let two = w37_secure_game_track(42, 75, 19, 21);
        let streams = w33_observed(&format!("{two}{one}"));
        let latest = w37_live_game(&streams);
        let tracks = steam_cohort(42, latest).expect("same proved process, distinct nodes");
        assert_eq!(tracks.iter().map(|s| s.stream_id.as_str()).collect::<Vec<_>>(), ["41", "42"]);
        let second = select_bound(BindingKind::Steam(42), latest, tracks[1]).unwrap();
        let first = select_bound(BindingKind::Steam(42), latest, tracks[0]).unwrap();
        assert_ne!(first.row_id(), second.row_id());
        assert!(dedicated_mute_confirmed(tracks[0], latest.backend, Some(&first)));
        assert!(!dedicated_mute_confirmed(tracks[1], latest.backend, Some(&second)));
        assert!(!dedicated_mute_confirmed(tracks[0], latest.backend, Some(&second)),
            "the same app/name/process is not the same stream");

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        focus.current = Some(second.row_id());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, vec![]).is_none());
        let reordered = w33_observed(&format!("{one}{two}"));
        let reordered_latest = w37_live_game(&reordered);
        let issued = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), reordered_latest, 1, vec![])
            .expect("same exact focused row after enumeration reorders");
        assert_eq!(issued.authorize(reordered_latest), Some(("42", TrackChange::Volume(26))));
        assert_eq!(focus.current, Some(second.row_id()));
        assert_eq!(gate.current_track(), Some(second.row_id()));
        assert!(issued.active());

        let mut current = format!("{one}{two}");
        let mut writes = 0;
        assert!(execute_pulse(&issued, 100, || true, |tool,args| match (tool,args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(current.clone()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            ("pactl", ["set-sink-input-volume", "42", gain]) => {
                writes += 1;
                current = format!("{one}{}", w37_secure_game_track(42, 75, 19, 26));
                assert_eq!(*gain, "17039");
                Some(String::new())
            }
            _ => panic!("unexpected synthetic command {tool} {args:?}"),
        }));
        assert_eq!(writes, 1);

        // Replaced numeric node cannot inherit the old target, even though
        // both the current Steam app and secure process have not changed.
        let replacement = w37_secure_game_track(42, 99, 19, 60);
        let changed = w33_observed(&format!("{one}{replacement}"));
        let new_latest = w37_live_game(&changed);
        assert!(issued.authorize(new_latest).is_none());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), new_latest, 1, vec![]).is_none());
        assert!(!issued.active());

        let fresh = steam_cohort(42, new_latest).unwrap();
        let new_binding = select_bound(BindingKind::Steam(42), new_latest, fresh[1]).unwrap();
        assert_ne!(new_binding.row_id(), second.row_id());
        focus.current = Some(new_binding.row_id());
        let fresh_intent = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), new_latest, 1, vec![])
            .unwrap();
        assert_eq!(fresh_intent.authorize(new_latest), Some(("42", TrackChange::Volume(65))));
        // No background/closed view can preserve this group's old worker lease.
        gate.reset();
        assert!(!fresh_intent.active());
        assert!(!execute_pulse(&fresh_intent, 100, || true, |_,_| panic!("revoked group accessed provider")));
    }

    #[test]
    fn w42_failed_dedicated_child_receipt_only_ends_that_tracks_held_drag() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let one = w37_secure_game_track(41, 74, 19, 38);
        let two = w37_secure_game_track(42, 75, 19, 21);
        let streams = w33_observed(&format!("{one}{two}"));
        let latest = w37_live_game(&streams);
        let first_id = select_bound(BindingKind::Steam(42), latest, &streams[0]).unwrap().row_id();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        focus.current = Some(first_id);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, vec![]).is_none());
        let first = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 1, vec![]).unwrap();
        assert_eq!(first.authorize(latest), Some(("41", TrackChange::Volume(43))));

        let row_offset = gate.group_rows[&42].gain_rect.unwrap().top()
            - gate.group_rows[&41].gain_rect.unwrap().top();
        let pos = Pos2::new(538.0, 135.0 + row_offset);
        let button = |pressed| vec![Event::PointerMoved(pos), Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        }];
        let sent = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, button(true))
            .expect("visible second track owns the real press");
        assert_eq!(sent.authorize(latest).map(|(id, _)| id), Some("42"));
        assert!(gate.group_rows[&42].pointer_owner);
        assert!(gate.owns_receipt(&sent) && gate.owns_receipt(&first));

        // Exercise row-local cancellation without assuming a realistic second
        // concurrent pointer. Canceling 42 must not clear sibling 41's state.
        gate.group_rows.get_mut(&41).unwrap().pointer_owner = true;
        gate.cancel_receipt_gesture(&sent);
        assert!(gate.group_rows[&41].pointer_owner);
        assert!(!gate.group_rows[&42].pointer_owner);
        assert!(gate.owns_receipt(&sent), "the live failure remains attributable");
        let moved = vec![Event::PointerMoved(Pos2::new(570.0, pos.y))];
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, moved).is_none());
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, button(false)).is_none());
        let fresh = draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), latest, 0, button(true)).unwrap();
        assert_eq!(fresh.authorize(latest).map(|(id, _)| id), Some("42"));

        let replacement = w37_secure_game_track(42, 99, 19, 21);
        let replaced_streams = w33_observed(&format!("{one}{replacement}"));
        let replaced = w37_live_game(&replaced_streams);
        assert!(draw(&ctx, &mut textures, &mut focus, &mut gate, Some(42), replaced, 0, button(false)).is_none());
        assert!(!gate.owns_receipt(&sent) && !gate.owns_receipt(&fresh));
        assert!(gate.owns_receipt(&first), "unchanged track keeps its own receipt lease");
    }

    #[test]
    fn w37_cohort_requires_same_secure_birth_and_never_ignores_ambiguous_competitor() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let one = w37_secure_game_track(41, 74, 19, 38);
        let two = w37_secure_game_track(42, 75, 19, 21);
        let good = w33_observed(&format!("{one}{two}"));
        let latest = w37_live_game(&good);
        let binding = select_bound(BindingKind::Steam(42), latest, &good[0]).unwrap();
        let intent = Intent { binding, visit: Arc::new(AtomicBool::new(true)),
            gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change: TrackChange::Volume(45) };
        for bad in [
            w37_secure_game_track(42, 75, 20, 21), // different process
            w15_stream(42, 75, 19, Some(21), "no"), // self report alone
            w37_secure_game_track(42, 74, 19, 21), // serial collision
            w37_secure_game_track(41, 75, 19, 21), // numeric ID collision
            w37_secure_game_track(42, 75, 19, 21).replace("Twin", "pw-play"),
        ] {
            let rows = w33_observed(&format!("{one}{bad}"));
            assert!(steam_cohort(42, w37_live_game(&rows)).is_none());
            assert!(intent.authorize(w37_live_game(&rows)).is_none());
        }
        let mut recycled = good.clone();
        recycled[1].pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap().process_start = 900;
        assert!(steam_cohort(42, w37_live_game(&recycled)).is_none());
        assert!(intent.authorize(w37_live_game(&recycled)).is_none());
        for owner in [None, Some(AudioScope { account: 18, ..w15_owner() }),
            Some(AudioScope { playing_revision: 9, ..w15_owner() }),
            Some(AudioScope { playing: Some(77), ..w15_owner() })] {
            assert!(intent.authorize(Publication { owner, ..latest }).is_none());
        }

        // A local shortcut must use its exact existing direct-child lease,
        // not a synthetic Steam profile or another process's claimed PID.
        let live = Arc::new(AtomicBool::new(true));
        let authority = w33_lease(7, &live);
        let a = w33_track(41, Some(74), 20, Some(19), 38);
        let b = w33_track(42, Some(75), 20, Some(19), 21);
        let shortcut = w33_observed(&format!("{a}{b}"));
        let scope = w33_publication(&shortcut);
        let members = shortcut_cohort(authority.identity, scope).unwrap();
        let binding = select_bound(BindingKind::Shortcut(authority.clone()), scope, members[1]).unwrap();
        let intent = Intent { binding, visit: Arc::new(AtomicBool::new(true)),
            gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change: TrackChange::Volume(26) };
        assert_eq!(intent.authorize(scope), Some(("42", TrackChange::Volume(26))));
        live.store(false, Ordering::Release);
        assert!(intent.authorize(scope).is_none());
    }

    #[test]
    fn qam_observed_mean_rounds_native_channels_once() {
        let observed = |raw: &str| parse_pulse_stream_sample(raw).streams[0].observed_pulse_volume();
        let capped = w36_stereo(74, 17476, 52428);
        assert_eq!(parse_pactl_list_sink_inputs(&capped)[0].observed_pulse_volume(), Some(54));
        assert_eq!(observed(&capped), Some(53));

        for (left, right, expected) in [
            (0, 0, 0),
            (0, 1, 1), // Nonzero native gain is not silence even when printed as 0%.
            (0, 5898, 4),
            (0, 5899, 5), // The same printed 9% straddles an aggregate half-step.
            (65536, 65536, 100),
            (u32::MAX / 2, u32::MAX / 2, 150),
        ] {
            assert_eq!(observed(&w36_stereo(74, left, right)), Some(expected), "{left}/{right}");
        }
        let noisy_silence = w36_stereo(74, 0, 0).replacen("0 / 0%", "0 / 1%", 1);
        assert_eq!(observed(&noisy_silence), Some(0));
        assert_eq!(observed(&w36_stereo(74, 0, u32::MAX / 2 + 1)), None);
    }

    #[test]
    fn w36_reused_pid_cannot_rebind_stale_node_and_fresh_node_needs_new_gesture() {
        let sample = |serial, ticks, exited| {
            observe_pulse_tracks(&mut |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(w37_secure_game_track(41,serial,19,38)),
                ("/usr/bin/cat", ["/proc/19/stat"]) => {
                    let stat = w15_start(19, ticks);
                    Some(if exited { stat.replace(") S ", ") Z ") } else { stat })
                }
                _ => None,
            }, None).unwrap()
        };
        fn live_game(streams: &[AppAudioStream]) -> Publication<'_> {
            Publication { owner: Some(w15_owner()), streams, backend: StreamBackend::ObservedPulseSinkInput }
        }
        let first = sample(74, 732, false);
        let old = select(Some(42), live_game(&first)).unwrap();
        let mut gate = Gate::default();
        gate.track_births.observe(live_game(&first));
        assert!(gate.track_births.permits(&old));
        let pressed = Gesture::Pointer { pressed: true, down: true, released: false, captured: true };
        let released = Gesture::Pointer { pressed: false, down: false, released: true, captured: false };
        assert!(gate.reduce(1, Some(&old), pressed, false, Some(55)).is_none());
        let old_drag = gate.reduce(2, Some(&old), pressed, false, Some(55)).unwrap();
        assert!(old_drag.active());

        let exited = sample(74, 732, true);
        assert!(select(Some(42), live_game(&exited)).is_none());
        assert!(old.verified_stream(live_game(&exited)).is_none());
        assert!(gate.reduce(3, None, released, false, Some(55)).is_none());
        assert!(!old_drag.active());

        let reused = sample(74, 900, false);
        let same_node = select(Some(42), live_game(&reused)).unwrap();
        gate.track_births.observe(live_game(&reused));
        assert!(!gate.track_births.permits(&same_node));
        assert!(!gate.track_births.permits(&old));
        assert!(old.verified_stream(live_game(&reused)).is_none());

        let replacement = sample(102, 900, false);
        let new = select(Some(42), live_game(&replacement)).unwrap();
        gate.track_births.observe(live_game(&replacement));
        assert!(gate.track_births.permits(&new));
        assert_ne!(old.row_id(), new.row_id());
        assert!(gate.reduce(4, Some(&new), released, false, Some(55)).is_none());
        let directed = Gesture::Pad { previous: Some(new.row_id()), current: Some(new.row_id()) };
        assert!(gate.reduce(5, Some(&new), directed, false, Some(55)).is_some());
    }

    #[test]
    fn w15_game_relaunch_never_inherits_the_old_live_process() {
        let raw = w37_secure_game_track(41,74,19,38);
        let intent = w15_intent(&raw, TrackChange::Volume(45));
        let mut streams = parse_observed_pulse_streams(&raw);
        streams[0].pulse_receipt = Some(intent.binding.receipt);
        let initial = Publication { owner: Some(w15_owner()), streams: &streams,
            backend: StreamBackend::ObservedPulseSinkInput };
        let mut gate = GameProcesses::default();
        assert!(gate.permits(&select(Some(42), initial).unwrap(), initial));
        let relaunched = Publication { owner: Some(AudioScope { playing_revision: 9, ..w15_owner() }),
            ..initial };
        assert!(!gate.permits(&select(Some(42), relaunched).unwrap(), relaunched));
        let owner = relaunched.owner;
        streams[0].pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap().process_start = 811;
        let fresh = Publication { streams: &streams, owner,
            backend: StreamBackend::ObservedPulseSinkInput };
        assert!(gate.permits(&select(Some(42), fresh).unwrap(), fresh));
    }


    #[test]
    fn w52_empty_exit_retires_dedicated_game_readout_and_held_lease() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let raw=w37_secure_game_track(41,74,19,38).replace("Twin","Synthetic-current-track");
        let streams=w33_observed(&raw);
        let initial=w37_live_game(&streams);
        let id=select(Some(42),initial).unwrap().row_id();
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme=Theme::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(800.0,600.0));
        let mut focus=Focus::default();
        let mut gate=Gate::default();
        fn contains_label(shape:&egui::Shape)->bool {
            match shape {
                egui::Shape::Text(text)=>text.galley.text().contains("Synthetic-current-track"),
                egui::Shape::Vec(shapes)=>shapes.iter().any(contains_label),
                _=>false,
            }
        }
        let mut paint=|scope:Publication<'_>,game,delta| {
            let mut intent=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui| {
                focus.current=Some(id);
                focus.begin(ui,None,false);
                let mut rows=DrawerRows{ui,theme:&theme,focus:&mut focus,clip:screen,
                    span:Rangef::new(160.0,620.0),y:90.0,s:1.0,active:true,place:Place::Page,open_style:true};
                intent=gate.draw(&mut rows,Step{item:Some(id),delta},game,Some(scope),true,false);
            });
            textures.finish(&mut out);
            (intent,out.shapes.iter().any(|shape|contains_label(&shape.shape)))
        };
        assert_eq!(paint(initial,Some(42),0).1,true);
        let sent=paint(initial,Some(42),1).0.expect("fresh visible pad intent");
        let empty=Publication{owner:Some(AudioScope{playing:None,playing_revision:9,..w15_owner()}),
            streams:&[],backend:StreamBackend::ObservedPulseSinkInput};
        assert!(paint(empty,None,1).0.is_none());
        assert!(!sent.active());
        let relaunched=Publication{owner:Some(AudioScope{playing_revision:10,..w15_owner()}),..initial};
        let (stale,stale_label)=paint(relaunched,Some(42),1);
        assert!(stale.is_none()&&!stale_label);
        assert!(gate.current_track().is_none());
    }

    fn w33_owner() -> AudioScope {
        AudioScope { account: 17, login: 5, playing: None, playing_revision: 8 }
    }

    fn w33_lease(serial: u64, live: &Arc<AtomicBool>) -> ShortcutAuthority {
        ShortcutAuthority {
            identity: ShortcutIdentity {
                owner: 17, launch_epoch: 5, key: Id::new("synthetic-shortcut"),
                serial, pid: 19, start_ticks: 732,
            },
            proof: ShortcutProof::Fixture(Arc::clone(live)),
        }
    }

    fn w33_track(id: u32, serial: Option<u64>, reported: u32, secure: Option<u32>, gain: u8) -> String {
        let native_gain = fixture_gain(gain);
        let mut row = format!("Sink Input #{id}\nSink: 9\nMute: no\nVolume: mono: {native_gain} / {gain}% / -1 dB\nProperties:\n\t\tapplication.name = \"Twin\"\n\t\tapplication.process.binary = \"fixture\"\n\t\tapplication.process.id = \"{reported}\"\n");
        if let Some(secure) = secure {
            row.push_str(&format!("\t\tpipewire.sec.pid = \"{secure}\"\n"));
        }
        if let Some(serial) = serial {
            row.push_str(&format!("\t\tobject.serial = \"{serial}\"\n"));
        }
        row
    }

    fn w33_observed(raw: &str) -> Vec<AppAudioStream> {
        observe_pulse_tracks(&mut |tool,args| match (tool,args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(raw.into()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            ("/usr/bin/cat", ["/proc/20/stat"]) => Some(w15_start(20, 733)),
            _ => None,
        }, None).unwrap()
    }

    fn w33_publication(streams: &[AppAudioStream]) -> Publication<'_> {
        Publication { owner: Some(w33_owner()), backend: StreamBackend::ObservedPulseSinkInput, streams }
    }

    #[test]
    fn w52_mixer_secondary_title_collision_uses_one_prefix_and_real_track_key() {
        for name in ["Twin".to_owned(), "Twin synthetic long application ".repeat(22).trim_end().to_owned()] {
            let first = w33_track(41, Some(74), 20, Some(19), 38).replace("Twin", &name);
            let second = w33_track(42, Some(75), 19, Some(20), 21).replace("Twin", &name);
            let literal = format!("1/2 · {name}");
            let third = w33_track(43, Some(76), 20, Some(19), 49).replace("Twin", &literal);
            let streams = w33_observed(&format!("{first}{second}{third}"));
            let p = w33_publication(&streams);
            let tracks = active_tracks(p);
            let labels = mixer_track_labels(&tracks);
            let wanted = [
                numbered_track_label(None, &name, 1, 3),
                numbered_track_label(None, &name, 2, 3),
                numbered_track_label(None, &literal, 3, 3),
            ];
            assert_eq!(labels.iter().map(|s| s.as_ref()).collect::<Vec<&str>>(),
                wanted.each_ref().map(String::as_str));
            let reversed: Vec<_> = streams.iter().rev().cloned().collect();
            let reversed_p = w33_publication(&reversed);
            let reversed_tracks = active_tracks(reversed_p);
            assert_eq!(mixer_track_labels(&reversed_tracks), labels);
            let exact = select_stream(None, p, tracks[1]).unwrap();
            let old = Intent { binding: exact.clone(), visit: Arc::new(AtomicBool::new(true)),
                gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change: TrackChange::Volume(26) };
            assert_eq!(old.authorize(reversed_p), Some(("42", TrackChange::Volume(26))));
            let replacement = second.replace("object.serial = \"75\"", "object.serial = \"97\"");
            let replaced = w33_observed(&format!("{third}{first}{replacement}"));
            let replacement_p = w33_publication(&replaced);
            let replacement_tracks = active_tracks(replacement_p);
            assert_eq!(mixer_track_labels(&replacement_tracks), labels);
            assert_ne!(select_stream(None, replacement_p, replacement_tracks[1]).unwrap().row_id(), exact.row_id());
            assert!(old.authorize(replacement_p).is_none(), "same display ordinal never grants old track receipt");

            // Actual draw uses the same presentation name for the level
            // header, overflow continuation and independent mute control.
            for scale in [1.25, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let theme = Theme::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 2200.0));
                let mut focus = Focus::default();
                let mut mixer = Mixer::default();
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: Rangef::new(160.0, 620.0), y: 90.0, s: scale,
                        active: true, place: Place::Page, open_style: true,
                    };
                    assert!(mixer.draw(&mut rows, Step { item: None, delta: 0 },
                        Some(p), true, false).is_none());
                });
                textures.finish(&mut output);
                fn collect(shape: &egui::Shape, clip: Rect, out: &mut Vec<(String, String)>) {
                    match shape {
                        egui::Shape::Text(text) => {
                            let bounds = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                            if bounds.is_positive() && clip.contains_rect(bounds) {
                                let shown: String = text.galley.rows.iter()
                                    .flat_map(|row| row.row.glyphs.iter().map(|glyph| glyph.chr)).collect();
                                out.push((text.galley.text().to_owned(), shown));
                            }
                        }
                        egui::Shape::Vec(children) => {
                            for child in children { collect(child, clip, out); }
                        }
                        _ => {}
                    }
                }
                let mut texts = Vec::new();
                for shape in &output.shapes {
                    collect(&shape.shape, screen.intersect(shape.clip_rect), &mut texts);
                }
                for (i, title) in wanted.iter().enumerate() {
                    let prefix = format!("{}/3 · ", i + 1);
                    let mute_prefix = format!("{} · {prefix}", super::super::t!("Muted"));
                    let mute = format!("{} · {title}", super::super::t!("Muted"));
                    let visible = texts.iter().filter(|(job, shown)| job == title
                        && shown.starts_with(&prefix)).count();
                    assert!(visible >= if name.len() > 100 { 2 } else { 1 },
                        "level header and long continuation retain the same prefix at scale {scale}");
                    assert!(texts.iter().any(|(job, shown)| job == &mute && shown.starts_with(&mute_prefix)),
                        "independent mute retains the same short identifier at scale {scale}");
                    let binding = select_stream(None, p, tracks[i]).unwrap();
                    assert_eq!(mixer.rows[&binding.numeric_id].current_track(), Some(binding.row_id()));
                }
            }
        }
    }

    #[test]
    fn w52_mixer_independent_mute_row_keeps_the_same_named_track_when_gain_is_clipped() {
        // Identical very long names, but distinct current sink-input identities.
        // The second stream has only a real mute readback, never a fabricated gain.
        let name = "\u{5408}\u{6210}\u{957f}\u{5e94}\u{7528}\u{540d}".repeat(24);
        let first = w33_track(41, Some(74), 20, Some(19), 38).replace("Twin", &name);
        let second = w33_track(42, Some(75), 19, Some(20), 21)
            .replace("Twin", &name).replace("21%", "unknown").replace("Mute: no", "Mute: yes");
        let streams = w33_observed(&format!("{first}{second}"));
        let publication = w33_publication(&streams);
        assert_eq!(streams[0].observed_pulse_volume(), Some(38));
        assert_eq!(streams[1].observed_pulse_volume(), None);
        assert_eq!(streams[0].observed_pulse_mute(), Some(false));
        assert_eq!(streams[1].observed_pulse_mute(), Some(true));
        assert_eq!(streams[0].app_name, streams[1].app_name);
        let bindings = [
            select_stream(None, publication, &streams[0]).unwrap(),
            select_stream(None, publication, &streams[1]).unwrap(),
        ];
        let mute_ids = bindings.each_ref().map(|binding| qa_id(&format!("{}:mute", binding.row_key())));
        assert_ne!(mute_ids[0], mute_ids[1]);
        assert!(!dedicated_mute_confirmed(&streams[1], publication.backend, Some(&bindings[1])),
            "the original independently actionable mixer row is not a dedicated badge");
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 1280.0));
        let mut focus = Focus::default();
        let mut mixer = Mixer::default();

        // Inspect the genuinely painted glyphs, not just the unelided job text.
        fn visible_text(shape: &egui::Shape, clip: Rect, result: &mut Vec<(String, String)>) {
            match shape {
                egui::Shape::Text(text) => {
                    let bounds = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    if bounds.is_positive() && clip.contains_rect(bounds) {
                        let shown: String = text.galley.rows.iter()
                            .flat_map(|row| row.row.glyphs.iter().map(|glyph| glyph.chr)).collect();
                        result.push((text.galley.text().to_owned(), shown));
                    }
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes { visible_text(shape, clip, result); }
                }
                _ => {}
            }
        }
        let mut frame = |clip: Rect, selected: Id, press: bool, delta: i32| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(clip);
                focus.current = Some(selected);
                focus.begin(ui, None, press);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip,
                    span: Rangef::new(160.0, 620.0), y: 90.0, s: 1.5,
                    active: true, place: Place::Page, open_style: true,
                };
                intent = mixer.draw(&mut rows, Step { item: Some(selected), delta },
                    Some(publication), true, false);
                rows.focus.end(&[selected], selected);
            });
            textures.finish(&mut out);
            let rects = [41, 42].map(|id| {
                let gate = &mixer.rows[&id];
                (gate.gain_rect, gate.mute_rect)
            });
            let mut text = Vec::new();
            for shape in &out.shapes {
                visible_text(&shape.shape, clip.intersect(shape.clip_rect), &mut text);
            }
            (intent, rects, text)
        };
        let (intent, full, _) = frame(screen, mute_ids[0], false, 0);
        assert!(intent.is_none());
        assert!(full[0].0.is_some());
        assert!(full[1].0.is_none(), "mute-only stream has no gain lease");
        for (index, selected) in mute_ids.into_iter().enumerate() {
            let mute = full[index].1.expect("complete original independent mute row");
            let clip = Rect::from_min_max(egui::pos2(screen.left(), mute.top()),
                egui::pos2(screen.right(), mute.bottom()));
            assert!(!clip.intersects(full[0].0.unwrap()), "gain is actually offscreen");
            let (intent, cropped, painted) = frame(clip, selected, false, 1);
            assert!(intent.is_none(), "a direction on mute cannot become gain");
            assert_eq!(cropped[index], (None, Some(mute)));
            assert_eq!(cropped[1 - index], (None, None));
            let prefix = format!("{} \u{00b7} {}/2 \u{00b7} ", super::super::t!("Muted"), index + 1);
            let expected = format!("{prefix}{name}");
            assert!(painted.iter().any(|(job, shown)| job == &expected
                && shown.starts_with(&format!("{prefix}\u{5408}"))),
                "the complete verb, ordinal and start of the app name must be visible on the mute row: {painted:?}");
            let state = if index == 0 { super::super::t!("Off") } else { super::super::t!("On") };
            assert!(painted.iter().any(|(job, shown)| job == state && shown == state),
                "the separate actual mute readback must remain visible");
            let (confirmed, _, _) = frame(clip, selected, true, 0);
            let intent = confirmed.expect("fresh confirmation on the same actual visible mute row");
            assert!(intent.active());
            assert_eq!(intent.authorize(publication), Some((
                if index == 0 { "41" } else { "42" },
                TrackChange::Mute { was: index != 0, set: index == 0 },
            )));
            assert!(frame(clip, selected, false, 0).0.is_none(), "no replay of confirmation");
        }
    }

    #[test]
    fn m25h_mixer_repaint_cannot_borrow_the_sibling_controls_gesture() {
        let a = w33_track(41, Some(74), 19, Some(19), 38);
        let b = w33_track(42, Some(75), 20, Some(20), 21);
        let complete = w33_observed(&format!("{a}{b}"));
        let mut gain_missing = complete.clone();
        gain_missing[1].pulse_receipt.as_mut().unwrap().observed_gain = false;
        let mut mute_missing = complete.clone();
        mute_missing[1].pulse_receipt.as_mut().unwrap().observed_mute = None;
        let mut muted = complete.clone();
        muted[1].pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
        muted[1].muted = true;
        let reordered = [complete[1].clone(), complete[0].clone()];
        let latest = w33_publication(&complete);
        let neighbor = select_stream(None, latest, &complete[0]).unwrap().row_id();
        let target = select_stream(None, latest, &complete[1]).unwrap();
        let gain_id = target.row_id();
        let mute_id = qa_id(&format!("{}:mute", target.row_key()));
        assert_ne!(neighbor, gain_id);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 900.0));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let mut focus = Focus::default();
        let mut mixer = Mixer::default();
        let mut frame = |streams: &[AppAudioStream], id: Id, press: bool, delta: i32, fresh: bool| {
            let publication = w33_publication(streams);
            let mut intent = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    if fresh { stamp_gain_direction(ui.ctx(), delta.signum()); }
                    focus.current = Some(id);
                    focus.begin_drawer(ui, None, press, |_| false, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: Rangef::new(120.0, 640.0), y: 60.0, s: 1.0,
                        active: true, place: Place::Page, open_style: true,
                    };
                    intent = mixer.draw(&mut rows, Step { item: Some(id), delta },
                        Some(publication), true, false);
                    assert!(rows.focus.exists(id));
                    rows.focus.end(&[neighbor], neighbor);
                    assert_eq!(rows.focus.current, Some(id));
                },
            );
            textures.finish(&mut output);
            intent
        };
        assert!(frame(&complete, gain_id, false, 0, false).is_none());
        let held = frame(&reordered, gain_id, false, 1, false).unwrap();
        assert_eq!(held.authorize(latest), Some(("42", TrackChange::Volume(26))));
        assert!(frame(&gain_missing, gain_id, false, 1, false).is_none());
        assert!(!held.active());
        assert!(frame(&complete, gain_id, false, 1, false).is_none(),
            "the independently visible mute control cannot arm a restored gain row");
        assert!(frame(&complete, gain_id, false, 0, false).is_none());
        assert!(frame(&complete, gain_id, false, 1, false).is_none(),
            "neutral alone cannot give the restored gain a new direction witness");
        assert_eq!(frame(&complete, gain_id, false, 1, true).expect("fresh direction on restored gain").authorize(latest),
            Some(("42", TrackChange::Volume(26))));

        assert!(frame(&complete, mute_id, false, 0, false).is_none());
        let old_mute = frame(&complete, mute_id, true, 0, false).unwrap();
        assert!(frame(&mute_missing, mute_id, false, 0, false).is_none());
        assert!(!old_mute.active());
        assert!(frame(&complete, mute_id, true, 0, false).is_none(),
            "the independently visible gain cannot arm the restored mute row");
        assert!(frame(&muted, mute_id, true, 0, false).is_none(),
            "a changed readback on the same geometry cannot turn a queued confirm into unmute");
        assert!(frame(&muted, mute_id, false, 0, false).is_none());
        assert_eq!(frame(&muted, mute_id, true, 0, false).unwrap().authorize(w33_publication(&muted)),
            Some(("42", TrackChange::Mute { was: true, set: false })));
    }

    #[test]
    fn w52_mixer_mute_readback_ink_fits_the_actual_row_at_fractional_scale_and_dpr() {
        fn collect(shape: &egui::Shape, clip: Rect, out: &mut Vec<(String, String, Rect, Rect)>) {
            match shape {
                egui::Shape::Text(text) => {
                    let bounds = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    let shown = text.galley.rows.iter()
                        .flat_map(|row| row.row.glyphs.iter().map(|glyph| glyph.chr)).collect();
                    out.push((text.galley.text().to_owned(), shown, bounds, clip));
                }
                egui::Shape::Vec(children) => {
                    for child in children { collect(child, clip, out); }
                }
                _ => {}
            }
        }
        let prefix = format!("{} \u{00b7} 2/2 \u{00b7} \u{5408}", super::super::t!("Muted"));
        let title = format!("{prefix}{}", "\u{6210}\u{957f}\u{5e94}\u{7528}\u{540d}".repeat(25));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let span = Rangef::new(160.0, 620.0);
        let theme = Theme::default();
        for scale in [1.0, 1.25, 1.5] {
            for dpr in [1.0, 1.5] {
                for value in [super::super::t!("Off"), super::super::t!("On")] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
                    ui::install_fonts(&ctx);
                    let selected = Id::new("synthetic-mixer-mute-ink");
                    let mut focus = Focus::default();
                    let row = Rect::from_min_size(Pos2::new(span.min, 90.0),
                        vec2(span.span(), 48.0 * scale));
                    let clip = Rect::from_min_max(egui::pos2(screen.left(), row.top()),
                        egui::pos2(screen.right(), row.bottom()));
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                    let mut result = (true, false);
                    let mut actual_dpr = 0.0;
                    let mut output = ctx.run_ui(raw, |ui| {
                        ui.set_clip_rect(clip);
                        actual_dpr = ui.ctx().pixels_per_point();
                        focus.current = Some(selected);
                        focus.begin(ui, None, false);
                        let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip,
                            span, y: row.top(), s: scale, active: true, place: Place::Page, open_style: true };
                        result = draw_mixer_mute_button(&mut rows, selected, &title, value);
                        rows.focus.end(&[selected], selected);
                    });
                    textures.finish(&mut output);
                    assert_eq!(actual_dpr, dpr);
                    assert_eq!(result, (false, true), "only a visible readback, not an input action");
                    let mut painted = Vec::new();
                    for shape in &output.shapes {
                        collect(&shape.shape, clip.intersect(shape.clip_rect), &mut painted);
                    }
                    let state: Vec<_> = painted.iter().filter(|(job, _, _, _)| job == value).collect();
                    assert_eq!(state.len(), 1, "one actual state galley, no overpaint substitute");
                    let (_, shown, bounds, clip) = state[0];
                    assert_eq!(shown, value);
                    assert!(bounds.is_positive() && clip.contains_rect(*bounds));
                    assert!(row.contains_rect(*bounds), "state stays inside the actual hit row");
                    let label = painted.iter().find(|(job, shown, ink, clip)| job == &title
                        && shown.starts_with(&prefix) && ink.is_positive() && clip.contains_rect(*ink))
                        .expect("visible complete verb and ordinal plus the beginning of the real name");
                    assert!(label.2.right() < bounds.left(), "no label/state ink overlap");
                }
            }
        }
    }

    #[test]
    fn w51_action_budget_preserves_exact_mixer_focus_but_retires_old_lease() {
        let first = w33_track(41, Some(74), 20, Some(19), 38);
        let second = w33_track(42, Some(75), 19, Some(20), 21);
        let streams = w33_observed(&format!("{first}{second}"));
        let publication = w33_publication(&streams);
        let a = select_stream(None, publication, &streams[0]).unwrap();
        let b = select_stream(None, publication, &streams[1]).unwrap();
        assert_ne!(a.row_id(), b.row_id());
        assert_eq!(a.app_name, b.app_name);
        let a_id = a.row_id();
        let b_id = b.row_id();
        let b_mute = qa_id(&format!("{}:mute", b.row_key()));
        // Step.delta selects a direction. Check the real QAM
        // level control separately from the mixer's visit and dispatch gates.
        let start = streams[1].observed_pulse_volume().unwrap();
        assert_eq!((streams[1].stream_id.as_str(), start), ("42", 21));
        let one_right = {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus::default();
            focus.current = Some(b_id);
            let key = b.row_key();
            let mut step = |delta| slider(&ctx, &mut textures, &mut focus, &key, start, delta, vec![]).0;
            assert_eq!(step(0), None);
            assert_eq!(step(-1), Some(start - 5));
            let raised = step(1).unwrap();
            assert_eq!(raised, start + 5);
            raised
        };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let mut focus = Focus::default();
        focus.current = Some(b_id);
        let mut mixer = Mixer::default();
        let mut frame = |usable: bool, delta: i32, select: Option<Id>| {
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                if let Some(id) = select {
                    focus.current = Some(id);
                }
                let previous = focus.current;
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(160.0, 620.0), y: 90.0, s: 1.0,
                    active: true, place: Place::Page, open_style: true,
                };
                result = mixer.draw(&mut rows, Step { item: previous, delta },
                    Some(publication), usable, false);
                assert!(rows.focus.exists(a_id));
                assert!(rows.focus.exists(b_id));
                assert!(rows.focus.exists(b_mute));
                assert!(!rows.focus.end(&[a_id], a_id));
                assert_eq!(rows.focus.current, previous);
            });
            textures.finish(&mut output);
            result
        };
        assert!(frame(true, 0, None).is_none());
        let old = frame(true, 1, None).expect("same exact second stream");
        assert_eq!(old.authorize(publication), Some(("42", TrackChange::Volume(one_right))));
        // A master action elsewhere closes the dispatch budget for one pass,
        // but must not redirect focus to the adjacent identical-name app.
        assert!(frame(false, 1, None).is_none());
        assert!(old.authorize(publication).is_none());
        assert!(frame(true, 1, None).is_none(), "new visible visit required");
        let fresh = frame(true, 1, None).expect("new key on the rearmed second stream");
        assert!(!Arc::ptr_eq(&old.visit, &fresh.visit));
        assert_eq!(fresh.authorize(publication), Some(("42", TrackChange::Volume(one_right))));
        assert!(!execute_pulse(&old, 100, || true, |_, _| panic!("retired visit reached the backend")));

        // Exercise the normal identity checks, command and mandatory readback
        // against an in-memory sink. No other track or operation may be written.
        let mut inventory = format!("{first}{second}");
        let mut writes = 0;
        assert!(execute_pulse(&fresh, 100, || true, |tool, args| match (tool, args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(inventory.clone()),
            ("/usr/bin/cat", ["/proc/20/stat"]) => Some(w15_start(20, 733)),
            ("pactl", ["set-sink-input-volume", "42", gain]) => {
                writes += 1;
                assert_eq!(*gain, "17039"); // round((21 + 5) * 65536 / 100)
                inventory = format!("{first}{}", w33_track(42, Some(75), 19, Some(20), one_right));
                Some(String::new())
            }
            _ => panic!("unexpected synthetic command {tool} {args:?}"),
        }));
        assert_eq!(writes, 1);
        assert!(frame(true, 0, None).is_none(), "one key must not emit another intent");
        assert!(frame(false, 0, Some(b_mute)).is_none());
        assert!(fresh.authorize(publication).is_none());
        assert!(frame(true, 0, None).is_none());
    }

    #[test]
    fn w33_shortcut_only_unique_secure_birth_owns_the_track_not_the_name_or_self_report() {
        let live = Arc::new(AtomicBool::new(true));
        let lease = w33_lease(7, &live);
        let own = w33_track(41, Some(74), 20, Some(19), 38);
        let other = w33_track(42, Some(75), 19, Some(20), 21);
        let streams = w33_observed(&format!("{own}{other}"));
        let selected = select_shortcut(&lease, w33_publication(&streams)).unwrap();
        assert_eq!(selected.numeric_id, 41);
        assert!(matches!(&selected.kind, BindingKind::Shortcut(_)));
        assert!(select(None, w33_publication(&streams)).is_none());
        assert!(select_stream(None, w33_publication(&streams), &streams[1]).is_some());

        for competitor in [
            w33_track(42, Some(75), 19, Some(19), 22),
            w33_track(42, None, 19, Some(19), 22),
            w33_track(42, Some(74), 20, Some(20), 22), // recycled/duplicate serial
            w33_track(42, Some(75), 19, None, 22), // untrusted claim can only veto
        ] {
            let raw = format!("{own}{competitor}");
            assert!(select_shortcut(&lease, w33_publication(&w33_observed(&raw))).is_none());
        }
        let self_only = w33_observed(&w33_track(41, Some(74), 19, None, 38));
        assert!(select_shortcut(&lease, w33_publication(&self_only)).is_none());
        assert!(select_stream(None, w33_publication(&self_only), &self_only[0]).is_some());
        let mut recycled = streams.clone();
        recycled[0].pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap().process_start = 900;
        assert!(select_shortcut(&lease, w33_publication(&recycled)).is_none());
        for changed in [AudioScope { account: 18, ..w33_owner() },
            AudioScope { login: 6, ..w33_owner() }, AudioScope { playing: Some(42), ..w33_owner() }] {
            assert!(select_shortcut(&lease, Publication { owner: Some(changed), ..w33_publication(&streams) }).is_none());
        }
        live.store(false, Ordering::Release);
        assert!(selected.verified_stream(w33_publication(&streams)).is_none());
    }

    #[test]
    fn m7_w33_shortcut_gain_only_and_complete_row_gate() {
        let live = Arc::new(AtomicBool::new(true));
        let lease = w33_lease(7, &live);
        let raw = w33_track(41, Some(74), 20, Some(19), 38);
        // A real secure process proof still cannot manufacture gain. The
        // same exact track with only observed mute remains usable in Mixer.
        let mute_only = w33_observed(&raw.replace("38%", "unknown"));
        assert_eq!(mute_only[0].observed_pulse_volume(), None);
        assert_eq!(mute_only[0].observed_pulse_mute(), Some(false));
        assert!(select_shortcut(&lease, w33_publication(&mute_only)).is_none());
        let mixer = select_stream(None, w33_publication(&mute_only), &mute_only[0]).unwrap();
        let mute = Intent { binding: mixer, visit: Arc::new(AtomicBool::new(true)),
            gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change: TrackChange::Mute { was: false, set: true } };
        assert!(mute.authorize(w33_publication(&mute_only)).is_some());
        let neither = w33_observed(&raw.replace("38%", "unknown").replace("Mute: no", "Mute: unknown"));
        assert!(select_shortcut(&lease, w33_publication(&neither)).is_none());
        assert!(select_stream(None, w33_publication(&neither), &neither[0]).is_none());
        let mut gain_only = w33_observed(&raw.replace("Mute: no", "Mute: unknown"));
        gain_only[0].muted = true; // Legacy state alone is not an observed mute.
        let gain = select_shortcut(&lease, w33_publication(&gain_only)).unwrap();
        assert_eq!(gain_only[0].observed_pulse_volume(), Some(38));
        assert_eq!(gain_only[0].observed_pulse_mute(), None);
        assert!(!dedicated_mute_confirmed(&gain_only[0], StreamBackend::ObservedPulseSinkInput, Some(&gain)));
        let muted = w33_observed(&raw.replace("Mute: no", "Mute: yes"));
        let muted_binding = select_shortcut(&lease, w33_publication(&muted)).unwrap();
        assert_eq!(muted[0].observed_pulse_volume(), Some(38));
        assert!(dedicated_mute_confirmed(&muted[0], StreamBackend::ObservedPulseSinkInput, Some(&muted_binding)));
        assert!(!dedicated_mute_confirmed(&muted[0], StreamBackend::WirePlumberNode, Some(&muted_binding)));
        assert!(!dedicated_mute_confirmed(&muted[0], StreamBackend::ObservedPulseSinkInput, None));
        let known = w33_observed(&raw);
        let binding = select_shortcut(&lease, w33_publication(&known)).unwrap();
        let dedicated_mute = Intent { binding: binding.clone(), visit: Arc::new(AtomicBool::new(true)),
            gain_basis: None, owner_lease: None, write_evidence: None, visible_lease: None, change: TrackChange::Mute { was: false, set: true } };
        assert!(dedicated_mute.authorize(w33_publication(&known)).is_none());
        // Real native row geometry: before the horizontal crop a fresh
        // directed pad gesture may issue exactly one visible lease; after
        // the crop the old response cannot retain the dedicated gain lease.
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let cropped = Rect::from_min_max(Pos2::new(180.0, 0.0), screen.max);
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        let id = gain.row_id();
        focus.current = Some(id);
        let mut prior = None;
        for (i, clip) in [screen, screen, cropped].into_iter().enumerate() {
            let mut issued = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + i as f64 * 0.016), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip,
                    span: Rangef::new(160.0, 620.0), y: 90.0, s: 1.0,
                    active: true, place: Place::Page, open_style: true };
                issued = gate.draw_stream(&mut rows, Step { item: Some(id), delta: 1 },
                    &gain_only[0], StreamBackend::ObservedPulseSinkInput, "Fixture", Some(gain.clone()), true,
                    "fixture-readonly", false, false, true);
                rows.focus.end(&[id], id);
            });
            textures.finish(&mut output);
            match i {
                0 => assert!(issued.is_none()),
                1 => {
                    let intent = issued.expect("visible dedicated gain row");
                    assert!(intent.active());
                    prior = Some(intent);
                }
                _ => {
                    assert!(issued.is_none());
                    assert!(!prior.as_ref().expect("previous exact lease").active());
                }
            }
        }
    }

    #[test]
    fn w33_shortcut_worker_writes_only_exact_track_checks_replacement_and_never_replays_old_release() {
        let live = Arc::new(AtomicBool::new(true));
        let next_live = Arc::new(AtomicBool::new(true));
        let lease = w33_lease(7, &live);
        let next = w33_lease(8, &next_live);
        let raw = w33_track(41, Some(74), 20, Some(19), 38);
        let streams = w33_observed(&raw);
        let binding = select_shortcut(&lease, w33_publication(&streams)).unwrap();
        let newer = select_shortcut(&next, w33_publication(&streams)).unwrap();
        assert_ne!(binding.row_id(), newer.row_id());

        let mut gate = Gate::default();
        let pad = Gesture::Pad { previous: Some(binding.row_id()), current: Some(binding.row_id()) };
        assert!(gate.reduce(1, Some(&binding), pad, false, Some(45)).is_none());
        let intent = gate.reduce(2, Some(&binding), pad, false, Some(45)).unwrap();
        let mut writes = 0;
        let mut current = raw.clone();
        assert!(execute_pulse(&intent, 80, || true, |tool,args| match (tool,args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(current.clone()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
            ("pactl", ["set-sink-input-volume", "41", "29491"]) => {
                writes += 1; current = w33_track(41, Some(74), 20, Some(19), 45);
                Some(String::new())
            }
            _ => panic!("unexpected synthetic worker command"),
        }));
        assert_eq!(writes, 1);

        assert!(gate.reduce(3, Some(&binding), Gesture::Pointer {
            pressed: true, down: true, released: false, captured: true,
        }, false, None).is_none());
        live.store(false, Ordering::Release);
        assert!(gate.reduce(4, Some(&newer), Gesture::Pointer {
            pressed: false, down: false, released: true, captured: true,
        }, false, Some(5)).is_none());
        assert!(!execute_pulse(&intent, 80, || true, |_,_| panic!("revoked shortcut touched worker")));

        let pad = Gesture::Pad { previous: Some(newer.row_id()), current: Some(newer.row_id()) };
        let new_intent = gate.reduce(5, Some(&newer), pad, false, Some(50)).unwrap();
        let mut stale_writes = 0;
        assert!(!execute_pulse(&new_intent, 80, || true, |tool,args| match (tool,args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(raw.clone()),
            ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
            ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 900)),
            ("pactl", ["set-sink-input-volume", ..]) => { stale_writes += 1; Some(String::new()) }
            _ => panic!("unexpected synthetic worker command"),
        }));
        assert_eq!(stale_writes, 0);
    }

    fn w53_collect_texts(shape: &egui::Shape, clip: Rect, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => {
                let bounds = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                if bounds.is_positive() && clip.intersects(bounds) {
                    out.push(text.galley.text().to_owned());
                }
            }
            egui::Shape::Vec(children) => {
                for child in children {
                    w53_collect_texts(child, clip, out);
                }
            }
            _ => {}
        }
    }

    fn w53_frame_texts(output: &egui::FullOutput, clip: Rect) -> Vec<String> {
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            w53_collect_texts(&clipped.shape, clip.intersect(clipped.clip_rect), &mut texts);
        }
        texts
    }

    fn w53_steam_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        ctx
    }

    struct PartialCohortFrames {
        ctx: egui::Context,
        textures: FrameTextures,
        focus: Focus,
        gate: Gate,
        focused_track: Id,
        scale: f32,
    }

    impl PartialCohortFrames {
        fn new(complete: Publication<'_>, scale: f32) -> Self {
            let focused_track = select_bound(BindingKind::Steam(42), complete, &complete.streams[0])
                .expect("exact original track").row_id();
            let mut focus = Focus::default();
            focus.current = Some(focused_track);
            Self { ctx: w53_steam_ctx(), textures: FrameTextures::default(), focus,
                gate: Gate::default(), focused_track, scale }
        }

        fn frame(
            &mut self, latest: Publication<'_>, delta: i32, fresh: bool, events: Vec<Event>,
        ) -> (Option<Intent>, Vec<String>) {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 960.0));
            let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(self.scale);
            let theme = Theme::default();
            let mut intent = None;
            let mut out = self.ctx.run_ui(raw, |ui| {
                if fresh {
                    stamp_gain_direction(ui.ctx(), delta.signum());
                }
                let prev = self.focus.current;
                self.focus.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut self.focus, clip: screen,
                    span: Rangef::new(160.0, 790.0), y: 90.0, s: self.scale, active: true,
                    place: Place::Page, open_style: true,
                };
                intent = self.gate.draw_live_game(&mut rows, Step { item: prev, delta },
                    42, Some(latest), true, false);
                rows.focus.end(&[self.focused_track], self.focused_track);
            });
            let texts = self.textures.with_frame(&mut out, |frame, output| {
                assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                w53_frame_texts(output, screen)
            });
            (intent, texts)
        }
    }

    #[test]
    fn m29zt_qam_verified_cohort_keeps_partial_readback_without_authority() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let a = w37_secure_game_track(41, 74, 19, 38);
        let b = w37_secure_game_track(42, 75, 19, 21).replace("Mute: no", "Mute: yes");
        let missing = b.lines().filter(|line| !line.starts_with("Volume:")).collect::<Vec<_>>().join("
") + "
";
        let full = w33_observed(&format!("{a}{b}"));
        let partial = w33_observed(&format!("{a}{missing}"));
        assert_eq!(partial[0].observed_pulse_volume(), Some(38));
        assert_eq!(partial[1].observed_pulse_volume(), None);
        assert_eq!(partial[1].observed_pulse_mute(), Some(true));
        assert!(partial[1].pulse_receipt.and_then(PulseStreamReceipt::secure_process).is_some());
        let full = w37_live_game(&full);
        let seen = w37_live_game(&partial);

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42, 1.5] {
                    let mut frames = PartialCohortFrames::new(full, scale);
                    assert!(frames.frame(full, 0, false, vec![]).0.is_none());
                    let held = frames.frame(full, 1, false, vec![]).0.expect("full cohort can write");
                    assert!(held.authorize(seen).is_none(), "even an earlier live intent cannot use a partial snapshot");
                    let hint = super::super::t!("Use the mixer to unmute.");
                    for delta in [1, 0, -1] {
                        let (intent, text) = frames.frame(seen, delta, true, vec![]);
                        assert!(intent.is_none() && !held.active() && frames.gate.group_rows.is_empty());
                        assert!(text.iter().any(|s| s == "38%") && !text.iter().any(|s| s == "100%" || s == "21%"));
                        assert!(text.iter().any(|s| s == super::super::level_readout(None)));
                        let note = text.iter().find(|s| s.contains(hint)).expect("muted #42 has its own hint");
                        assert!(note.contains("2/2") && !note.contains("1/2"));
                    }

                    let unknown = w33_observed(&format!("{a}{}", missing.replace("Mute: yes", "Mute: unknown")));
                    let (_, text) = frames.frame(w37_live_game(&unknown), 0, false, vec![]);
                    assert!(text.iter().any(|s| s == "38%") && !text.iter().any(|s| s.contains(hint)));

                    for alter in [0, 1, 2, 3] {
                        let mut conflict = partial.clone();
                        let r = conflict[1].pulse_receipt.as_mut().unwrap();
                        match alter {
                            0 => r.serial = 74,
                            1 => r.track_owner.as_mut().unwrap().process_start += 1,
                            2 => r.track_owner.as_mut().unwrap().sink_serial += 1,
                            _ => r.track_owner = None,
                        }
                        let (intent, text) = frames.frame(w37_live_game(&conflict), 1, true, vec![]);
                        assert!(intent.is_none() && !text.iter().any(|s| s == "38%" || s.contains(hint)),
                            "conflicting member {alter} must not authorize a sibling or borrow a mute");
                    }
                    for scope in [
                        AudioScope { account: 99, ..w15_owner() },
                        AudioScope { playing: Some(77), ..w15_owner() },
                    ] {
                        let (intent, text) = frames.frame(Publication { owner: Some(scope), ..seen }, 1, true, vec![]);
                        assert!(intent.is_none() && !text.iter().any(|s| s == "38%" || s.contains(hint)));
                    }
                }
            });
        }
    }

    #[test]
    fn m29zt_qam_verified_cohort_gain_recovery_requires_fresh_gesture() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let a = w37_secure_game_track(41, 74, 19, 38);
        let b = w37_secure_game_track(42, 75, 19, 21);
        let missing = b.lines().filter(|line| !line.starts_with("Volume:")).collect::<Vec<_>>().join("
") + "
";
        let full = w33_observed(&format!("{a}{b}"));
        let partial = w33_observed(&format!("{a}{missing}"));
        let full = w37_live_game(&full);
        let partial = w37_live_game(&partial);

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42, 1.5] {
                    let mut frames = PartialCohortFrames::new(full, scale);
                    assert!(frames.frame(full, 0, false, vec![]).0.is_none());
                    let rect = frames.gate.group_rows[&41].gain_rect.unwrap();
                    let at = |x: f32| Pos2::new(rect.left() + rect.width() * x, rect.center().y);
                    let mouse = |pos, pressed| vec![Event::PointerMoved(pos), Event::PointerButton {
                        pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                    }];
                    let old = frames.frame(full, 0, false, mouse(at(0.75), true)).0.expect("real press");
                    assert!(frames.frame(partial, 1, false, vec![Event::PointerMoved(at(0.85))]).0.is_none());
                    assert!(!old.active());
                    let (restored, text) = frames.frame(full, 1, false, vec![]);
                    assert!(restored.is_none() && text.iter().any(|s| s == "21%"));
                    assert!(frames.frame(full, 0, false, mouse(at(0.85), false)).0.is_none());
                    frames.focus.current = Some(frames.focused_track);
                    for delta in [1, 0, 1, 0, 1] {
                        assert!(frames.frame(full, delta, false, vec![]).0.is_none(),
                            "neutral-looking repaint gaps cannot turn a stale repeated direction into a new edge");
                    }
                    let fresh = frames.frame(full, 1, true, vec![]).0.expect("fresh proven direction");
                    assert_eq!(fresh.authorize(full), Some(("41", TrackChange::Volume(43))));

                    assert!(frames.frame(partial, 0, false, vec![]).0.is_none());
                    frames.focus.current = Some(frames.focused_track);
                    assert!(frames.frame(full, 0, false, vec![]).0.is_none());
                    let new_rect = frames.gate.group_rows[&41].gain_rect.unwrap();
                    let point = Pos2::new(new_rect.left() + new_rect.width() * 0.71, new_rect.center().y);
                    let fresh_mouse = frames.frame(full, 0, false, mouse(point, true)).0.expect("new pointer press");
                    assert_eq!(fresh_mouse.authorize(full).map(|(id, _)| id), Some("41"));
                }
            });
        }
    }

    fn m42m_twin(id: &str, sink: u32, sink_serial: u64, gain: u8) -> AppAudioStream {
        let mut row = stream(id, "Twin", Some(42), gain);
        row.secure_pid = Some(19);
        let receipt = row.pulse_receipt.as_mut().unwrap();
        receipt.process_pid = Some(19);
        receipt.secure_pid = Some(19);
        receipt.observed_mute = Some(false);
        receipt.sink = sink;
        receipt.track_owner = Some(PulseTrackOwner { daemon_cookie: 7, process_start: 732, sink_serial });
        row
    }

    #[test]
    fn m42m_terminal_readback_requires_original_sink_instance() {
        let rows = [m42m_twin("41", 9, 500, 38), m42m_twin("42", 11, 601, 62)];
        let visit = Arc::new(AtomicBool::new(true));
        let now = Instant::now();
        let change = TrackChange::Mute { was: false, set: true };
        let note_for = |rows: &[AppAudioStream]| {
            let intent = Intent::mixer_probe_fixture(w37_live_game(rows), change);
            MixerTerminalNote::new(w15_owner(), visit.clone(), 3, 7, intent.note_identity(),
                MixerTerminalKind::Unconfirmed, now).unwrap()
        };
        let valid = |note: &MixerTerminalNote, rows: &[AppAudioStream]| {
            note.valid(Some(w15_owner()), Some(&visit), 3, Some(7), Some(w37_live_game(rows)), now)
        };
        let original = note_for(&rows);
        assert!(!original.valid(Some(w15_owner()), Some(&visit), 4, Some(7), Some(w37_live_game(&rows)), now),
            "a default-output cutover retires old receipts even when the rows look unchanged");
        let peer = note_for(&[rows[1].clone(), rows[0].clone()]);
        let mut current = rows.clone();
        current[0].volume_pct = 47;
        assert!(valid(&original, &current), "an ordinary readback is still the same route");
        current[0].pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap().sink_serial = 501;
        assert_eq!(rows[0].pulse_receipt.unwrap().focus_identity(), current[0].pulse_receipt.unwrap().focus_identity(),
            "navigation may follow the same track, unlike a terminal receipt");
        assert!(!valid(&original, &current), "a recycled numeric sink must retire the old terminal notice");
        assert!(valid(&peer, &current), "unchanged same-name peer keeps its own receipt");
        let replacement = note_for(&current);
        assert!(valid(&replacement, &current));
        assert!(!valid(&replacement, &rows));
    }

    #[test]
    fn m42m_held_game_gain_and_mixer_mute_reject_recycled_sink_or_pid() {
        let _launch = SyntheticLaunch::new(w52_observed_launch());
        let rows = [m42m_twin("41", 9, 500, 38), m42m_twin("42", 11, 601, 62)];
        let live = w37_live_game(&rows);
        let gain = TrackChange::Volume(48);
        let mute = TrackChange::Mute { was: false, set: true };
        let gain_for = |p: Publication<'_>, i: usize| {
            let row = &p.streams[i];
            Intent { binding: select_stream(Some(42), p, row).unwrap(),
                visit: Arc::new(AtomicBool::new(true)), owner_lease: None, write_evidence: None, visible_lease: None,
                gain_basis: Some(GainBasis { painted: row.observed_pulse_volume().unwrap(),
                    mute: row.observed_pulse_mute(), relative: false }), change: gain }
        };
        let old = gain_for(live, 0);
        let old_mute = Intent::mixer_probe_fixture(live, mute);
        let peer = gain_for(live, 1);
        assert_eq!(old.authorize(live), Some(("41", gain)));
        assert_eq!(old_mute.authorize(live), Some(("41", mute)));
        let changed = [m42m_twin("41", 9, 501, 19), rows[1].clone()];
        let fresh = w37_live_game(&changed);
        assert!(old.authorize(fresh).is_none() && old_mute.authorize(fresh).is_none());
        assert!(!old.matches_current_track(fresh));
        assert_eq!(gain_for(fresh, 0).binding.verified_stream(fresh).unwrap().observed_pulse_volume(), Some(19));
        assert_eq!(peer.binding.verified_stream(fresh).unwrap().observed_pulse_volume(), Some(62));
        assert_eq!(peer.authorize(fresh), Some(("42", gain)));
        assert_eq!(gain_for(fresh, 0).authorize(fresh), Some(("41", gain)));
        assert_eq!(Intent::mixer_probe_fixture(fresh, mute).authorize(fresh), Some(("41", mute)));
        let mut reborn = rows.clone();
        for row in &mut reborn {
            row.pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap().process_start = 901;
        }
        let p = w37_live_game(&reborn);
        assert!(old.authorize(p).is_none() && old_mute.authorize(p).is_none());
        assert!(gain_for(p, 0).authorize(p).is_none(), "old managed game launch cannot vouch for a reused PID");
        let _new_launch = SyntheticLaunch::new(SteamLaunch { process: (19, 901), ..w52_observed_launch() });
        for row in &mut reborn {
            row.pulse_receipt.as_mut().unwrap().serial += 1000; // genuinely new nodes for the new process
        }
        let renewed = w37_live_game(&reborn);
        assert_eq!(gain_for(renewed, 0).authorize(renewed), Some(("41", gain)));
        assert!(old.authorize(renewed).is_none());
    }

    #[test]
    fn m42m_drag_release_does_not_retarget_same_named_sibling_after_route_change() {
        let _launch = SyntheticLaunch::new(w52_observed_launch());
        let rows = [m42m_twin("41", 9, 500, 38), m42m_twin("42", 11, 601, 62)];
        let live = w37_live_game(&rows);
        let old_target = select_stream(Some(42), live, &rows[0]).unwrap();
        let changed = [rows[1].clone(), m42m_twin("41", 9, 501, 19)];
        let fresh = w37_live_game(&changed);
        let replacement = select_stream(Some(42), fresh, &changed[1]).unwrap();
        let mut gate = Gate::default();
        let pointer = |pressed, down, released| Gesture::Pointer { pressed, down, released, captured: true };
        assert!(gate.reduce(1, Some(&old_target), pointer(false, false, false), false, None).is_none());
        let mut sent = gate.reduce(2, Some(&old_target), pointer(true, true, false), false, Some(48)).unwrap();
        sent.gain_basis = Some(GainBasis { painted: 38, mute: Some(false), relative: false });
        assert_eq!(sent.authorize(live), Some(("41", TrackChange::Volume(48))));
        // Even with the old pointer capture still reported on the same numeric row.
        assert!(gate.reduce(3, Some(&replacement), pointer(false, true, false), false, Some(52)).is_none());
        assert!(!sent.active() && sent.authorize(fresh).is_none());
        assert!(gate.reduce(4, Some(&replacement), pointer(false, false, true), false, Some(52)).is_none());
        let mut new = gate.reduce(5, Some(&replacement), pointer(true, true, false), false, Some(31)).unwrap();
        new.gain_basis = Some(GainBasis { painted: 19, mute: Some(false), relative: false });
        assert_eq!(new.authorize(fresh), Some(("41", TrackChange::Volume(31))));
    }

    #[test]
    fn w53_m46q_same_name_peer_keeps_exact_row_when_other_app_reappears() {
        let app_a = m42m_twin("41", 9, 500, 38);
        let mut app_b = m42m_twin("42", 11, 601, 62);
        app_b.app_id = Some(43);
        app_b.secure_pid = Some(20);
        let b_receipt = app_b.pulse_receipt.as_mut().unwrap();
        b_receipt.game = Some(43);
        b_receipt.process_pid = Some(20);
        b_receipt.secure_pid = Some(20);
        b_receipt.track_owner.as_mut().unwrap().process_start = 733;
        let initial_rows = [app_a.clone(), app_b.clone()];
        let initial = w37_live_game(&initial_rows);
        let a = select_stream(None, initial, &initial_rows[0]).unwrap();
        let b = select_stream(None, initial, &initial_rows[1]).unwrap();
        assert_eq!(initial_rows[0].app_name, initial_rows[1].app_name);
        assert_eq!(initial_rows[0].binary_name, initial_rows[1].binary_name);
        assert_ne!(a.row_id(), b.row_id());
        let labels = mixer_track_labels(&active_tracks(initial));
        assert!(labels[0].starts_with("1/2"));
        assert!(labels[1].starts_with("2/2"));

        let still_rows = [app_b.clone()];
        let still_live = w37_live_game(&still_rows);
        let b_alone = select_stream(None, still_live, &still_rows[0]).unwrap();
        assert_eq!(mixer_track_labels(&active_tracks(still_live))[0], app_b.app_name.as_str());
        assert_eq!(b_alone.row_id(), b.row_id(), "a changing ordinal is not a new focus ID");

        let mut returned_a = app_a;
        returned_a.secure_pid = Some(21);
        returned_a.volume_pct = 44;
        let a_receipt = returned_a.pulse_receipt.as_mut().unwrap();
        a_receipt.serial += 1_000;
        a_receipt.process_pid = Some(21);
        a_receipt.secure_pid = Some(21);
        a_receipt.track_owner.as_mut().unwrap().process_start = 734;

        // The backend list order and one process change, but the other app's
        // receipt and its painted percentage are still the same.
        let returned_rows = [app_b, returned_a];
        let returned = w37_live_game(&returned_rows);
        let ordered = active_tracks(returned);
        assert_eq!(ordered[0].stream_id, "41");
        assert_eq!(ordered[1].stream_id, "42");
        assert_eq!(mixer_track_labels(&ordered), labels);
        let b_returned = select_stream(None, returned, ordered[1]).unwrap();
        let a_returned = select_stream(None, returned, ordered[0]).unwrap();
        assert_eq!(b_returned.row_id(), b.row_id());
        assert_ne!(a_returned.row_id(), a.row_id());
        assert_ne!(a_returned.row_id(), b.row_id());

        let touch = |pressed, down, released, captured| Gesture::Pointer { pressed, down, released, captured };
        let mut a_gate = Gate::default();
        let mut b_gate = Gate::default();
        assert!(a_gate.reduce(1, Some(&a), touch(false, false, false, false), false, None).is_none());
        assert!(b_gate.reduce(1, Some(&b), touch(false, false, false, false), false, None).is_none());
        let mut old = a_gate.reduce(2, Some(&a), touch(true, true, false, true), false, Some(49)).unwrap();
        old.gain_basis = Some(GainBasis { painted: 38, mute: Some(false), relative: false });
        assert_eq!(old.authorize(initial), Some(("41", TrackChange::Volume(49))));
        assert!(b_gate.reduce(2, Some(&b), touch(true, true, false, false), false, Some(49)).is_none());

        assert!(a_gate.reduce(3, None, touch(false, true, false, false), false, None).is_none());
        assert!(!old.active());
        assert!(b_gate.reduce(3, Some(&b_alone), touch(false, true, false, true), false, Some(49)).is_none());
        assert!(a_gate.reduce(4, Some(&a_returned), touch(false, false, true, true), false, Some(50)).is_none());
        assert!(b_gate.reduce(4, Some(&b_returned), touch(false, false, true, true), false, Some(50)).is_none());
        assert!(old.authorize(returned).is_none());

        let mut current = a_gate.reduce(5, Some(&a_returned), touch(true, true, false, true), false, Some(51)).unwrap();
        current.gain_basis = Some(GainBasis { painted: 44, mute: Some(false), relative: false });
        assert_eq!(current.authorize(returned), Some(("41", TrackChange::Volume(51))));
        assert!(current.authorize(initial).is_none());
        assert!(b_gate.reduce(5, Some(&b_returned), touch(true, true, false, false), false, Some(51)).is_none());
        assert_eq!(b_returned.verified_stream(returned).unwrap().observed_pulse_volume(), Some(62));
    }


    #[test]
    fn m48k_refused_and_delayed_notes_follow_exact_row_not_same_process_successor() {
        let rows = w33_observed(&format!("{}{}", w37_secure_game_track(41, 74, 19, 38),
            w37_secure_game_track(42, 75, 19, 62)));
        let latest = w37_live_game(&rows);
        let owner = latest.owner.unwrap();
        let target = Intent::mixer_probe_fixture(latest, TrackChange::Volume(43));
        let visit = Arc::new(AtomicBool::new(true));
        let now = Instant::now();
        let (old, peer) = (&rows[0], &rows[1]);
        assert_eq!(old.observed_pulse_volume(), Some(38));
        assert_eq!(peer.observed_pulse_volume(), Some(62));
        let refused = MixerTerminalNote::refused(owner, visit.clone(), 3, None, target.note_identity(), now).unwrap();
        let delayed = MixerTerminalNote::new(owner, visit.clone(), 3, 9, target.note_identity(),
            MixerTerminalKind::Unconfirmed, now).unwrap();
        assert!(refused.valid(Some(owner), Some(&visit), 3, None, Some(latest), now));
        assert!(!refused.valid(Some(owner), Some(&visit), 3, Some(1), Some(latest), now));
        assert!(delayed.mixer_label(Some(latest)).starts_with("1/2"));
        assert!(delayed.valid(Some(owner), Some(&visit), 3, Some(8), None, now));
        let next_rows = w33_observed(&w37_secure_game_track(42, 75, 19, 62));
        let next = w37_live_game(&next_rows);
        assert!(!delayed.valid(Some(owner), Some(&visit), 3, Some(9), Some(next), now));
        assert!(!refused.valid(Some(owner), Some(&visit), 3, None, Some(next), now));
        assert_eq!(next_rows[0].observed_pulse_volume(), Some(62));
        assert!(target.authorize(next).is_none());
    }


    #[test]
    fn m48k_missing_track_anchor_retires_only_proven_same_process_successor() {
        let old_rows = w33_observed(&w37_secure_game_track(41, 74, 19, 38));
        let peer_rows = w33_observed(&w37_secure_game_track(42, 75, 19, 62));
        let both = w33_observed(&format!("{}{}", w37_secure_game_track(41, 74, 19, 38),
            w37_secure_game_track(42, 75, 19, 62)));
        let other = w33_observed(&w37_secure_game_track(43, 76, 20, 80));
        let latest = w37_live_game(&old_rows);
        let binding = select_stream(None, latest, &old_rows[0]).unwrap();
        let id = binding.row_id();
        let now = Instant::now();
        let mut hold = TrackFocusHold::default();
        hold.remember(&binding, Some(id), now);
        assert_eq!(hold.valid_missing(Some(id), None, now), Some(id));
        assert_eq!(hold.valid_missing(Some(id), Some(w37_live_game(&both)), now), Some(id));
        assert_eq!(hold.valid_missing(Some(id), Some(w37_live_game(&other)), now), Some(id));
        assert_eq!(hold.valid_missing(Some(id), Some(w37_live_game(&peer_rows)), now), None);
        assert!(hold.0.is_none());
        assert_eq!(hold.valid_missing(Some(id), Some(latest), now), None);
        assert_eq!(peer_rows[0].observed_pulse_volume(), Some(62));
    }

    #[test]
    fn w53_mixer_unconfirmed_readback_keeps_scoped_terminal_note() {
        let sinks = format!("{W15_SINK}Sink #11\n\tProperties:\n\t\tobject.serial = \"602\"\n");
        let observe = |raw: &str| {
            observe_pulse_tracks(&mut |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(sinks.clone()),
                ("pactl", ["list", "sink-inputs"]) => Some(raw.to_owned()),
                ("/usr/bin/cat", ["/proc/19/stat"]) => Some(w15_start(19, 732)),
                _ => None,
            }, None).unwrap()
        };
        let raw_a = w33_track(41, Some(74), 19, Some(19), 38);
        let moved_sink = raw_a.replace("Sink: 9\n", "Sink: 11\n");
        let reused_serial = raw_a.replace("object.serial = \"74\"", "object.serial = \"99\"");
        let streams_a = observe(&raw_a);
        let streams_moved = observe(&moved_sink);
        let streams_reused = observe(&reused_serial);
        let owner = w33_owner();
        let pub_a = Publication { owner: Some(owner), backend: StreamBackend::ObservedPulseSinkInput, streams: &streams_a };
        let pub_moved = Publication { owner: Some(owner), backend: StreamBackend::ObservedPulseSinkInput, streams: &streams_moved };
        let pub_reused = Publication { owner: Some(owner), backend: StreamBackend::ObservedPulseSinkInput, streams: &streams_reused };
        let pub_empty = Publication { owner: Some(owner), backend: StreamBackend::ObservedPulseSinkInput, streams: &[] };
        let binding_a = select_stream(None, pub_a, &streams_a[0]).unwrap();
        let mute_id = qa_id(&format!("{}:mute", binding_a.row_key()));

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::Russian] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    for kind in [MixerTerminalKind::TimedOut, MixerTerminalKind::Unconfirmed] {
                        let ctx = w53_steam_ctx();
                        let mut textures = FrameTextures::default();
                        let theme = Theme::default();
                        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 960.0));
                        let pane = Rect::from_min_size(egui::pos2(360.0, 40.0), vec2(520.0, 760.0));
                        let mut focus = Focus::default();
                        focus.current = Some(mute_id);
                        let mut mixer = Mixer::default();
                        let visit = Arc::new(AtomicBool::new(true));
                        let global_rev = 3_u64;
                        let t0 = Instant::now();
                        let mut terminal: Option<MixerTerminalNote> = None;

                        let mut run_frame = |mixer: &mut Mixer, latest: Option<Publication<'_>>, press: bool, now: Instant, note: &mut Option<MixerTerminalNote>, latest_id: Option<u64>| {
                            let mut intent = None;
                            let mut out = ctx.run_ui(
                                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                                |ui| {
                                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                                    child.set_clip_rect(pane);
                                    let prev = focus.current;
                                    focus.begin_drawer(&child, None, press, |_| false, false);
                                    let mut rows = DrawerRows {
                                        ui: &child, theme: &theme, focus: &mut focus, clip: pane,
                                        span: Rangef::new(pane.left() + 24.0, pane.right() - 24.0),
                                        y: pane.top() + 24.0, s: scale, active: true,
                                        place: Place::Page, open_style: true,
                                    };
                                    intent = mixer.draw(&mut rows, Step { item: prev, delta: 0 }, latest, true, false);
                                    if note.as_ref().is_some_and(|n| !n.valid(Some(owner), Some(&visit), global_rev, latest_id, latest, now)) {
                                        *note = None;
                                    }
                                    if let Some(n) = note.as_ref() {
                                        rows.note(n.kind().label());
                                    }
                                    rows.focus.end(&[mute_id], mute_id);
                                },
                            );
                            let texts = textures.with_frame(&mut out, |frame, output| {
                                assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                                w53_frame_texts(output, pane)
                            });
                            (intent, texts)
                        };

                        // Settle then submit one fresh mute intent on drawn row A.
                        assert!(run_frame(&mut mixer, Some(pub_a), false, t0, &mut terminal, None).0.is_none());
                        let submitted = run_frame(&mut mixer, Some(pub_a), true, t0, &mut terminal, None)
                            .0.expect("fresh mute gesture on exact drawn row");
                        assert!(mixer.owns_receipt(&submitted));

                        // Latch terminal failure before `publication == None` drops live Gates.
                        mixer.cancel_receipt_gesture(&submitted);
                        terminal = MixerTerminalNote::new(
                            owner, Arc::clone(&visit), global_rev, 7,
                            submitted.note_identity(), kind, t0,
                        );
                        assert_eq!(terminal.as_ref().map(MixerTerminalNote::request_id), Some(7));

                        // Frame with cleared sample (`publication == None`): write authority is gone,
                        // but the scoped terminal notice remains visible alongside read-loss copy.
                        let (cleared_intent, cleared_texts) = run_frame(&mut mixer, None, true, t0 + Duration::from_secs(1), &mut terminal, Some(7));
                        assert!(cleared_intent.is_none());
                        assert!(!mixer.owns_receipt(&submitted) && !submitted.active());
                        assert!(terminal.is_some());
                        assert!(cleared_texts.iter().any(|s| s == super::super::t!("Cannot read audio output.")));
                        assert!(cleared_texts.iter().any(|s| s == kind.label()),
                            "explicit terminal note must not be lost on cleared sample ({lang:?}, {scale}, {kind:?}): {cleared_texts:?}");

                        // Independent re-read returns the exact same row A: old held press cannot fire,
                        // while the scoped terminal notice stays visible for this exact row.
                        let (reread_intent, reread_texts) = run_frame(&mut mixer, Some(pub_a), true, t0 + Duration::from_secs(2), &mut terminal, Some(7));
                        assert!(reread_intent.is_none(), "reappearing row must never inherit held press");
                        assert!(terminal.is_some());
                        assert!(reread_texts.iter().any(|s| s == kind.label()));

                        // Verify every retirement boundary: TTL, newer request, sink move,
                        // reused serial, missing row, global cutover, account switch, Back/reopen.
                        let latched = terminal.as_ref().unwrap();
                        assert!(!latched.valid(Some(owner), Some(&visit), global_rev, Some(7), Some(pub_a), t0 + MIXER_TERMINAL_NOTE_TTL));
                        assert!(!latched.valid(Some(owner), Some(&visit), global_rev, Some(8), Some(pub_a), t0 + Duration::from_secs(2)));
                        assert!(!latched.valid(Some(owner), Some(&visit), global_rev, Some(7), Some(pub_moved), t0 + Duration::from_secs(2)));
                        assert!(!latched.valid(Some(owner), Some(&visit), global_rev, Some(7), Some(pub_reused), t0 + Duration::from_secs(2)));
                        assert!(!latched.valid(Some(owner), Some(&visit), global_rev, Some(7), Some(pub_empty), t0 + Duration::from_secs(2)));
                        assert!(!latched.valid(Some(owner), Some(&visit), global_rev + 1, Some(7), Some(pub_a), t0 + Duration::from_secs(2)));
                        let other_account = AudioScope { account: 99, ..owner };
                        assert!(!latched.valid(Some(other_account), Some(&visit), global_rev, Some(7), Some(pub_a), t0 + Duration::from_secs(2)));
                        let reopened_visit = Arc::new(AtomicBool::new(true));
                        assert!(!latched.valid(Some(owner), Some(&reopened_visit), global_rev, Some(7), Some(pub_a), t0 + Duration::from_secs(2)));
                        visit.store(false, Ordering::Release);
                        assert!(!latched.valid(Some(owner), Some(&visit), global_rev, Some(7), Some(pub_a), t0 + Duration::from_secs(2)));

                        // Fresh gesture after settle on the re-read row A creates a brand-new lease.
                        let (fresh, _) = run_frame(&mut mixer, Some(pub_a), true, t0 + Duration::from_secs(3), &mut terminal, Some(7));
                        let fresh = fresh.expect("fresh gesture after settled re-read");
                        assert!(terminal.is_none(), "revoked visit cleared old terminal note");
                        assert!(!Arc::ptr_eq(&submitted.visit, &fresh.visit));
                    }
                }
            });
        }
    }

    #[test]
    fn m53l_mixer_passive_fallback_never_inherits_held_game_direction() {
        // Same label, independently proved native tracks. Give the browser
        // only a gain row so the actual focus reconciliation picks its gain,
        // not its adjacent mute. No host audio service is ever consulted.
        let mut browser = stream("41", "Twin", None, 21);
        let mut game = stream("42", "Twin", Some(42), 38);
        let mut game_peer = stream("43", "Twin", Some(42), 62);
        for (row, pid, serial, birth) in [
            (&mut browser, 20, 74, 733), (&mut game, 19, 75, 732),
            (&mut game_peer, 19, 76, 732),
        ] {
            row.secure_pid = Some(pid);
            let r = row.pulse_receipt.as_mut().unwrap();
            r.process_pid = Some(pid);
            r.secure_pid = Some(pid);
            r.serial = serial;
            r.track_owner = Some(PulseTrackOwner {
                daemon_cookie: 11, process_start: birth, sink_serial: 17,
            });
            r.observed_mute = None;
        }
        let initial = [browser.clone(), game.clone(), game_peer.clone()];
        let reordered = [game_peer.clone(), browser.clone(), game.clone()];
        let only_browser = [browser.clone()];
        // Recycled selected numeric track, now from another game/process.
        let mut foreign = game.clone();
        foreign.app_id = Some(99);
        foreign.secure_pid = Some(20);
        let r = foreign.pulse_receipt.as_mut().unwrap();
        r.game = Some(99);
        r.process_pid = Some(20);
        r.secure_pid = Some(20);
        r.serial = 99;
        r.track_owner.as_mut().unwrap().process_start = 733;
        let mut unreadable = foreign.clone();
        unreadable.pulse_receipt.as_mut().unwrap().observed_gain = false;
        let conflict = [browser.clone(), foreign];
        let readonly_conflict = [browser.clone(), unreadable];
        fn publication(streams: &[AppAudioStream]) -> Publication<'_> {
            Publication { owner: Some(w15_owner()), backend: StreamBackend::ObservedPulseSinkInput, streams }
        }
        let start = publication(&initial);
        let a = select_stream(None, start, &game).unwrap().row_id();
        let b = select_stream(None, start, &browser).unwrap().row_id();
        for boundary in [0, 1, 2] {
            let ctx = w53_steam_ctx();
            let mut textures = FrameTextures::default();
            let theme = Theme::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 1200.0));
            let mut focus = Focus::default();
            focus.current = Some(a);
            let mut mixer = Mixer::default();
            let mut draw = |m: &mut Mixer, focus: &mut Focus, latest: Publication<'_>,
                            delta: i32, fresh: bool| {
                let mut intent = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    if fresh { stamp_gain_direction(ui.ctx(), delta.signum()); }
                    let prev = focus.current;
                    focus.begin_drawer(ui, None, false, |_| false, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus, clip: screen,
                        span: Rangef::new(160.0, 820.0), y: 30.0, s: 1.0,
                        active: true, place: Place::Page, open_style: true,
                    };
                    intent = m.draw(&mut rows, Step { item: prev, delta }, Some(latest), true, false);
                    rows.focus.end(&[b], b);
                });
                textures.finish(&mut out);
                intent
            };
            assert!(draw(&mut mixer, &mut focus, start, 0, false).is_none());
            let old = draw(&mut mixer, &mut focus, start, 1, true).unwrap();
            assert_eq!(old.authorize(start), Some(("42", TrackChange::Volume(43))));
            let repeat = draw(&mut mixer, &mut focus, publication(&reordered), -1, false).unwrap();
            assert_eq!(repeat.authorize(publication(&reordered)), Some(("42", TrackChange::Volume(33))));
            assert!(mixer.owns_receipt(&old));
            mixer.retire_track_route(42);
            mixer.retire_track_route(43);
            assert!(!old.active() && !repeat.active());
            let missing = publication(&only_browser);
            assert!(draw(&mut mixer, &mut focus, missing, 1, false).is_none());
            assert_eq!(focus.current, Some(a));
            // Deterministic expiry uses the fixture's existing deadline;
            // no sleeping, shortened production timeout, or user operation.
            let visible = match boundary {
                1 => publication(&conflict),
                2 => publication(&readonly_conflict),
                _ => missing,
            };
            if boundary != 0 {
                assert!(draw(&mut mixer, &mut focus, visible, 1, false).is_none());
            } else {
                mixer.focus_hold.0.as_mut().unwrap().deadline = Instant::now();
                assert!(draw(&mut mixer, &mut focus, missing, 1, false).is_none());
            }
            let fallback = focus.current.expect("actual Focus::end reconciliation");
            assert_ne!(fallback, a);
            if boundary == 2 { assert_eq!(fallback, b); }
            assert!(draw(&mut mixer, &mut focus, visible, 1, false).is_none(),
                "held game direction must not write a passively chosen different track");
            assert!(draw(&mut mixer, &mut focus, visible, 0, false).is_none());
            assert!(draw(&mut mixer, &mut focus, visible, -1, false).is_none());
            let fresh = draw(&mut mixer, &mut focus, visible, 1, true).unwrap();
            let expected = if fallback == b { "41" } else { "42" };
            assert_eq!(fresh.authorize(visible).unwrap().0, expected);
            // Close and reopen; late old intent must not follow the new visit.
            mixer.reset();
            assert!(!old.active() && !fresh.active());
            assert!(old.authorize(start).is_none());
            assert!(!execute_pulse(&old, 100, || true, |_, _|
                panic!("late retired game intent reached synthetic command sink")));
            assert!(!execute_pulse(&fresh, 100, || true, |_, _|
                panic!("closed mixer intent reached synthetic command sink")));
            assert!(draw(&mut mixer, &mut focus, publication(&[]), 1, false).is_none());
            assert!(mixer.probe_targets().is_empty());
            focus.current = Some(a);
            assert!(draw(&mut mixer, &mut focus, start, 0, false).is_none());
            assert!(draw(&mut mixer, &mut focus, start, 1, false).is_none());
            let returned = draw(&mut mixer, &mut focus, start, 1, true).unwrap();
            assert_eq!(returned.authorize(start), Some(("42", TrackChange::Volume(43))));
        }
    }

    #[test]
    fn w53_mixer_unrelated_tail_track_loss_keeps_current_exact_row() {
        use super::super::super::system::audio_mixer::route_change::lost_proven_tracks;
        let raw_head = w33_track(40, Some(73), 20, Some(20), 60).replace("Twin", "HeadApp");
        let raw_a = w33_track(41, Some(74), 19, Some(19), 38).replace("Twin", "CurrentApp");
        let raw_b = w33_track(42, Some(75), 20, Some(20), 21).replace("Twin", "TailApp");
        let ab = w33_observed(&format!("{raw_a}{raw_b}"));
        let a_only = w33_observed(&raw_a);
        let head_a = w33_observed(&format!("{raw_head}{raw_a}"));

        // Tail B exiting reports only {42}, leaving untouched A (#41) continuous.
        let tail_loss = lost_proven_tracks(&ab, &a_only);
        assert_eq!(tail_loss.lost_ids, BTreeSet::from([42]));
        assert!(!tail_loss.unparseable);
        let head_loss = lost_proven_tracks(&head_a, &a_only);
        assert_eq!(head_loss.lost_ids, BTreeSet::from([40]));
        assert!(!head_loss.unparseable);

        let pub_ab = w33_publication(&ab);
        let pub_a = w33_publication(&a_only);
        let pub_head_a = w33_publication(&head_a);
        let a_id = select_stream(None, pub_ab, &ab[0]).unwrap().row_id();

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::Russian] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 1200.0));
                    let pane = Rect::from_min_size(egui::pos2(360.0, 20.0), vec2(520.0, 1080.0));
                    let mut focus = Focus::default();
                    focus.current = Some(a_id);
                    let mut mixer = Mixer::default();

                    let mut draw_step = |mixer: &mut Mixer, latest: Publication<'_>, delta: i32, fresh: bool| {
                        let mut intent = None;
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                if fresh {
                                    stamp_gain_direction(ui.ctx(), delta.signum());
                                }
                                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                                child.set_clip_rect(pane);
                                let prev = focus.current;
                                focus.begin_drawer(&child, None, false, |_| false, false);
                                let mut rows = DrawerRows {
                                    ui: &child, theme: &theme, focus: &mut focus, clip: pane,
                                    span: Rangef::new(pane.left() + 24.0, pane.right() - 24.0),
                                    y: pane.top() + 24.0, s: scale, active: true,
                                    place: Place::Page, open_style: true,
                                };
                                intent = mixer.draw(&mut rows, Step { item: prev, delta }, Some(latest), true, false);
                                rows.focus.end(&[a_id], a_id);
                            },
                        );
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };

                    // Paint [A, B], submit fresh gesture on A.
                    assert!(draw_step(&mut mixer, pub_ab, 0, false).is_none());
                    let keep = draw_step(&mut mixer, pub_ab, 1, false).expect("fresh step on A");
                    assert_eq!(keep.authorize(pub_ab), Some(("41", TrackChange::Volume(43))));
                    assert!(mixer.owns_receipt(&keep));

                    // Unrelated tail B (#42) exits: retire only #42, A keeps its Gate/receipt/position.
                    for lost_id in &tail_loss.lost_ids {
                        mixer.retire_track_route(*lost_id);
                    }
                    assert!(mixer.owns_receipt(&keep) && keep.active(),
                        "unrelated tail exit must not wipe untouched A's receipt");
                    let next = draw_step(&mut mixer, pub_a, 1, false)
                        .expect("untouched A keeps exact position and accepts step after tail B exits");
                    assert_eq!(next.authorize(pub_a), Some(("41", TrackChange::Volume(43))));
                    assert!(mixer.owns_receipt(&keep));

                    // Real global Mono / Sink cutover retires ALL rows and receipts.
                    mixer.retire_route_gestures();
                    assert!(!mixer.owns_receipt(&keep) && !keep.active());
                    assert!(draw_step(&mut mixer, pub_a, 1, false).is_none(), "post-cutover first paint cannot inherit input");

                    // Head row ABOVE A disappearing moves A upward: moved row must NOT inherit input.
                    mixer.reset();
                    assert!(draw_step(&mut mixer, pub_head_a, 0, false).is_none());
                    assert!(draw_step(&mut mixer, pub_head_a, 1, false).is_none(),
                        "held repeat after mixer reset must not write without fresh direction edge");
                    let moved_old = draw_step(&mut mixer, pub_head_a, 1, true).expect("settled A below Head");
                    for lost_id in &head_loss.lost_ids {
                        mixer.retire_track_route(*lost_id);
                    }
                    assert!(draw_step(&mut mixer, pub_a, 1, false).is_none(),
                        "moved row A (after Head above exited) must never inherit input on the shift frame");
                    assert!(!moved_old.active());
                    let after_shift = draw_step(&mut mixer, pub_a, 1, false).expect("fresh step after A settles at new position");
                    assert_eq!(after_shift.authorize(pub_a), Some(("41", TrackChange::Volume(43))));

                    // Back/reopen and account switch retire everything immediately.
                    mixer.reset();
                    assert!(!after_shift.active());
                    let other_account = Publication {
                        owner: Some(AudioScope { account: 99, ..w33_owner() }),
                        ..pub_a
                    };
                    assert!(after_shift.authorize(other_account).is_none());
                }
            });
        }
    }

    #[test]
    fn w53_qam_mixer_distinguishes_no_playing_apps_from_unknown_inventory() {
        use super::super::super::system::audio_mixer::parse_wpctl_status;
        let wpctl_stale = parse_wpctl_status(
            "PipeWire fixture\nAudio\n ├─ Sinks:\n │ * 31. Speaker [vol: 0.50]\n ├─ Sources:\n │ * 17. Mic [vol: 0.65]\n └─ Streams:\n   99. Previous Song [vol: 0.70]\nVideo\n"
        );
        let wpctl_empty = parse_wpctl_status(
            "PipeWire fixture\nAudio\n ├─ Sinks:\n │ * 31. Speaker [vol: 0.50]\n ├─ Sources:\n │ * 17. Mic [vol: 0.65]\n └─ Streams:\nVideo\n"
        );

        // 1. Confirmed empty Pulse beats stale WirePlumber residual stream.
        let inv_empty = observe_pulse_inventory(&mut |tool, args| match (tool, args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => Some(String::new()),
            _ => None,
        }, None);
        assert_eq!(inv_empty, PulseInventory::ConfirmedEmpty);
        let (empty_streams, empty_backend) = resolve_mixer_inventory(inv_empty, Some(wpctl_stale.clone()));
        assert!(empty_streams.is_empty());
        assert_eq!(empty_backend, Some(StreamBackend::ObservedPulseSinkInput));

        // 2. Pulse command failure + empty WirePlumber -> Unknown (None), never ConfirmedEmpty.
        let inv_fail = observe_pulse_inventory(&mut |tool, args| match (tool, args) {
            ("pactl", ["info"]) => Some(W15_INFO.into()),
            ("pactl", ["list", "sink-inputs"]) => None,
            _ => None,
        }, None);
        assert_eq!(inv_fail, PulseInventory::Unknown);
        assert_eq!(resolve_mixer_inventory(inv_fail, Some(wpctl_empty.clone())), (Vec::new(), None));

        // 3. Unparseable Pulse output or missing daemon cookie -> Unknown.
        for bad in [
            "Connection failure: Connection refused\n",
            "Sink Input #abc\nSink: 9\n",
            "Sink Input #41\nunrecognized garbage\n",
        ] {
            let inv_bad = observe_pulse_inventory(&mut |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(bad.into()),
                _ => None,
            }, None);
            assert_eq!(inv_bad, PulseInventory::Unknown, "malformed output must be Unknown: {bad:?}");
        }
        let no_cookie_empty = observe_pulse_inventory(&mut |tool, args| match (tool, args) {
            ("pactl", ["info"]) => None,
            ("pactl", ["list", "sink-inputs"]) => Some(String::new()),
            _ => None,
        }, None);
        assert_eq!(no_cookie_empty, PulseInventory::Unknown);

        // 4. Pulse failure + non-empty WirePlumber -> read-only WirePlumberNode fallback (zero write).
        let (fallback_streams, fallback_backend) = resolve_mixer_inventory(PulseInventory::Unknown, Some(wpctl_stale));
        assert_eq!(fallback_backend, Some(StreamBackend::WirePlumberNode));
        assert_eq!(fallback_streams.len(), 1);
        assert!(fallback_streams[0].pulse_receipt.is_none());
        let fallback_pub = Publication {
            owner: Some(w33_owner()),
            backend: StreamBackend::WirePlumberNode,
            streams: &fallback_streams,
        };
        assert!(select_stream(None, fallback_pub, &fallback_streams[0]).is_none());

        // 5. Same-name new serial returning after ConfirmedEmpty requires a fresh gesture.
        let raw_v1 = w33_track(41, Some(74), 19, Some(19), 38);
        let raw_v2 = w33_track(41, Some(90), 19, Some(19), 52);
        let streams_v1 = w33_observed(&raw_v1);
        let streams_v2 = w33_observed(&raw_v2);
        let pub_v1 = w33_publication(&streams_v1);
        let pub_v2 = w33_publication(&streams_v2);
        let pub_confirmed_empty = Publication {
            owner: Some(w33_owner()),
            backend: StreamBackend::ObservedPulseSinkInput,
            streams: &[],
        };
        let id_v1 = select_stream(None, pub_v1, &streams_v1[0]).unwrap().row_id();
        let id_v2 = select_stream(None, pub_v2, &streams_v2[0]).unwrap().row_id();
        assert_ne!(id_v1, id_v2);

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                assert_ne!(mixer_empty_roster_note(), super::super::t!("Cannot read audio output."));
                assert_ne!(mixer_empty_roster_note(), super::super::t!("Unavailable"));
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 960.0));
                    let pane = Rect::from_min_size(egui::pos2(360.0, 40.0), vec2(520.0, 760.0));
                    let mut focus = Focus::default();
                    let mut mixer = Mixer::default();

                    let mut draw_state = |latest: Option<Publication<'_>>, target: Option<Id>, press: bool, delta: i32, fresh: bool| {
                        if let Some(id) = target { focus.current = Some(id); }
                        let mut intent = None;
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                if fresh { stamp_gain_direction(ui.ctx(), delta.signum()); }
                                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                                child.set_clip_rect(pane);
                                let prev = focus.current;
                                focus.begin_drawer(&child, None, press, |_| false, false);
                                let mut rows = DrawerRows {
                                    ui: &child, theme: &theme, focus: &mut focus, clip: pane,
                                    span: Rangef::new(pane.left() + 24.0, pane.right() - 24.0),
                                    y: pane.top() + 24.0, s: scale, active: true,
                                    place: Place::Page, open_style: true,
                                };
                                intent = mixer.draw(&mut rows, Step { item: prev, delta }, latest, true, false);
                                if let Some(id) = target { rows.focus.end(&[id], id); }
                            },
                        );
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                            w53_frame_texts(output, pane)
                        });
                        (intent, texts)
                    };

                    // Confirmed empty vs Unknown render distinct messages with zero actions.
                    let (empty_act, empty_texts) = draw_state(Some(pub_confirmed_empty), None, true, 1, false);
                    assert!(empty_act.is_none());
                    assert!(empty_texts.iter().any(|s| s == mixer_empty_roster_note()),
                        "confirmed empty must show dedicated empty copy: {empty_texts:?}");
                    assert!(!empty_texts.iter().any(|s| s == super::super::t!("Cannot read audio output.")));

                    let (unk_act, unk_texts) = draw_state(None, None, true, 1, false);
                    assert!(unk_act.is_none());
                    assert!(unk_texts.iter().any(|s| s == super::super::t!("Cannot read audio output.")));
                    assert!(!unk_texts.iter().any(|s| s == mixer_empty_roster_note()));

                    // Read-only WirePlumber fallback renders row with zero write authority.
                    let (fb_act, fb_texts) = draw_state(Some(fallback_pub), None, true, 1, false);
                    assert!(fb_act.is_none());
                    assert!(fb_texts.iter().any(|s| s.contains("Previous Song")));

                    // Same-page reconnect: v1 -> ConfirmedEmpty -> same-name new-serial v2.
                    assert!(draw_state(Some(pub_v1), Some(id_v1), false, 0, false).0.is_none());
                    let old = draw_state(Some(pub_v1), Some(id_v1), false, 1, false).0.expect("v1 step");
                    assert!(draw_state(Some(pub_confirmed_empty), None, true, 1, false).0.is_none());
                    assert!(!old.active());
                    assert!(draw_state(Some(pub_v2), Some(id_v2), false, 1, false).0.is_none(),
                        "new-serial returning row must not consume old gesture on first paint");
                    for delta in [1, 0, -1, 1] {
                        assert!(draw_state(Some(pub_v2), Some(id_v2), false, delta, false).0.is_none(),
                            "held/neutral directions have no current proof after roster loss");
                    }
                    let fresh = draw_state(Some(pub_v2), Some(id_v2), false, 1, true).0
                        .expect("fresh gesture on settled new-serial row");
                    assert_eq!(fresh.authorize(pub_v2), Some(("41", TrackChange::Volume(57))));
                    assert!(fresh.authorize(pub_v1).is_none());
                }
            });
        }
    }

    #[test]
    fn w53_mixer_opener_clipped_confirm_only_reveals() {
        use egui::{TouchDeviceId, TouchId, TouchPhase};
        let opener_id = qa_id("audio-mixer");
        let neighbor_id = qa_id("w53-mixer-opener-neighbor");

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese, i18n::Lang::Russian] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 900.0));
                    let pane = Rect::from_min_size(egui::pos2(380.0, 60.0), vec2(440.0, 460.0));
                    let full_clip_pane = Rect::from_min_size(pane.min, vec2(pane.width(), 140.0));
                    let half_bottom_clip = Rect::from_min_size(pane.min, vec2(pane.width(), 170.0));
                    let side_clip = Rect::from_min_size(pane.min, vec2(pane.width() - 28.0, pane.height()));

                    let mut section = super::super::SectionState::default();
                    section.focus.current = Some(opener_id);
                    let mut gate = MixerOpenerGate::default();
                    let mut open = false;
                    let mut time = 1.0_f64;

                    let mut run = |gate: &mut MixerOpenerGate, section: &mut super::super::SectionState, clip: Rect, y: f32, cur_scale: f32, press: bool, events: Vec<Event>, is_open: bool| {
                        time += 0.05;
                        let mut toggled = false;
                        let mut moved = false;
                        let mut row_rect = Rect::NOTHING;
                        let mut out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(screen),
                                time: Some(time),
                                events,
                                ..Default::default()
                            },
                            |ui| {
                                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                                child.set_clip_rect(clip);
                                section.focus.begin_drawer(&child, None, press, |_| false, false);
                                let mut rows = DrawerRows {
                                    ui: &child, theme: &theme, focus: &mut section.focus, clip,
                                    span: Rangef::new(pane.left() + 16.0, pane.right() - 16.0),
                                    y, s: cur_scale, active: true, place: Place::Page, open_style: true,
                                };
                                toggled = draw_mixer_opener(gate, &mut rows, opener_id, is_open, true, true);
                                moved = rows.focus.moved;
                                row_rect = rows.focus.focused().map(|(r, _)| r).unwrap_or(Rect::NOTHING);
                                let next = rows.next_rect(48.0);
                                assert!(!rows.focus.item(rows.ui, neighbor_id, next, clip, Place::Page).activated,
                                    "clipped opener A must not bleed into neighboring row");
                                rows.focus.end(&[opener_id], opener_id);
                            },
                        );
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                            w53_frame_texts(output, clip)
                        });
                        (toggled, moved, row_rect, texts)
                    };

                    // 1. Fully offscreen (below clip): A only reveals (`moved == true`), never toggles.
                    let (toggled, moved, _, _) = run(&mut gate, &mut section, full_clip_pane, pane.top() + 260.0, scale, true, vec![], open);
                    assert!(!toggled && moved, "offscreen confirm must reveal only ({lang:?}, {scale})");

                    // 2. Half-clipped at bottom edge: A only reveals (`moved == true`), never toggles.
                    let (toggled, moved, half_rect, _) = run(&mut gate, &mut section, half_bottom_clip, pane.top() + 145.0, scale, true, vec![], open);
                    assert!(!toggled && moved, "half-clipped bottom confirm must reveal only ({lang:?}, {scale})");
                    assert!(half_bottom_clip.intersects(half_rect) && !half_bottom_clip.contains_rect(half_rect));

                    // 3. Narrow side-clipped row: A only reveals, touch cannot activate.
                    let (toggled, moved, _, _) = run(&mut gate, &mut section, side_clip, pane.top() + 40.0, scale, true, vec![], open);
                    assert!(!toggled && moved, "side-clipped confirm must reveal only");

                    // 4. First fully visible frame after scroll: stale A must NOT toggle yet.
                    let (toggled, _, rect, texts) = run(&mut gate, &mut section, pane, pane.top() + 40.0, scale, true, vec![], open);
                    assert!(!toggled, "first fully visible frame must settle before confirming");
                    assert!(texts.iter().any(|s| s == super::super::t!("Per-app volume")));

                    // 5. Next frame at identical view: fresh A toggles open ONCE.
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, scale, true, vec![], open);
                    assert!(toggled, "fresh A on settled complete row toggles once");
                    open = !open;

                    // 6. Held A on immediate post-toggle frame does NOT double-toggle.
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, scale, true, vec![], open);
                    assert!(!toggled, "held A immediately after toggle must not re-toggle");

                    // 7. Return from mixer/details (`retire` + `restore_mixer_parent`): stale A does not trigger.
                    open = false;
                    gate.retire();
                    restore_mixer_parent(&mut section, opener_id);
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, scale, true, vec![], open);
                    assert!(!toggled, "return frame stale A must not reopen mixer");
                    // Idle frame settles Focus's return fence so step 8 exercises
                    // MixerOpenerGate's own touch arming and rescale revocation.
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, scale, false, vec![], open);
                    assert!(!toggled);

                    // 8. Touch press at `scale`, then rescale (142% <-> 150%) before release -> does not trigger.
                    let other_scale = if (scale - 1.42).abs() < 0.01 { 1.5 } else { 1.42 };
                    let pos = rect.center();
                    let touch = |down: bool| vec![
                        Event::Touch {
                            device_id: TouchDeviceId(1), id: TouchId(1),
                            phase: if down { TouchPhase::Start } else { TouchPhase::End },
                            pos, force: None,
                        },
                        Event::PointerMoved(pos),
                        Event::PointerButton { pos, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
                    ];
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, scale, false, touch(true), open);
                    assert!(!toggled);
                    assert!(gate.pointer_armed.is_some(), "settled touch down must arm opener");
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, other_scale, false, touch(false), open);
                    assert!(!toggled, "touch release after scale change must not trigger");
                    assert!(gate.pointer_armed.is_none(), "scale change must revoke armed touch");

                    // 9. Fresh settled touch press + release at `other_scale` triggers ONCE.
                    let (toggled, _, rect2, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, other_scale, false, vec![], open);
                    assert!(!toggled);
                    let pos2 = rect2.center();
                    let touch2 = |down: bool| vec![
                        Event::Touch {
                            device_id: TouchDeviceId(1), id: TouchId(2),
                            phase: if down { TouchPhase::Start } else { TouchPhase::End },
                            pos: pos2, force: None,
                        },
                        Event::PointerMoved(pos2),
                        Event::PointerButton { pos: pos2, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
                    ];
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, other_scale, false, touch2(true), open);
                    assert!(!toggled);
                    let (toggled, _, _, _) = run(&mut gate, &mut section, pane, pane.top() + 40.0, other_scale, false, touch2(false), open);
                    assert!(toggled, "fresh settled touch press+release toggles once");
                }
            });
        }
    }

    #[test]
    fn w53_full_mixer_late_visible_track_gets_bounded_readonly_probe() {
        // 16 distinct background PIDs (100..116) + running Steam game (id=41, pid=19)
        // + 18th late non-Steam browser stream (id=150, serial=1500, pid=150).
        let bg: String = (100..116_u32)
            .map(|pid| {
                let label = if pid == 100 { "Browser Media".to_owned() } else { format!("BgApp-{pid}") };
                w33_track(pid, Some(u64::from(pid) * 10), pid, Some(pid), 30).replace("Twin", &label)
            })
            .collect();
        let game = w37_secure_game_track(41, 74, 19, 45);
        let browser = w33_track(150, Some(1500), 150, Some(150), 64).replace("Twin", "Browser Media");
        let raw = format!("{bg}{game}{browser}\t\tapplication.id = \"fixture.browser.A\"\n\t\tpipewire.access.portal.app_id = \"portal.browser.A\"\n");
        let raw_b = raw.replace("portal.browser.A", "portal.browser.B");
        let scope = w15_owner();

        let run_poll_for = |raw: &str, priority: Option<PulsePriority>, browser_birth: u64| {
            let mut probed_order = Vec::new();
            let streams = observe_pulse_tracks(&mut |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(raw.to_owned()),
                ("/usr/bin/cat", [path]) => {
                    probed_order.push(path.to_string());
                    let pid = path.strip_prefix("/proc/")?.strip_suffix("/stat")?.parse::<u32>().ok()?;
                    let birth = match pid {
                        19 => 732,
                        150 => browser_birth,
                        p => u64::from(p) + 500,
                    };
                    Some(w15_start(pid, birth))
                }
                _ => panic!("unexpected synthetic probe {tool} {args:?}"),
            }, priority).unwrap();
            let unique_probed: BTreeSet<_> = probed_order.iter().cloned().collect();
            assert_eq!(unique_probed.len(), MAX_MULTI_PROCESSES, "must preserve strict 16-PID budget");
            (streams, probed_order)
        };
        let run_poll = |priority, browser_birth| run_poll_for(&raw, priority, browser_birth);

        // Repeated same-order polls without MixerVisible: game (pid 19) is proved,
        // 16 distinct PIDs exhaust budget, and late browser stream #150 stays read-only.
        let (initial, _) = run_poll(Some(PulsePriority::Playing(scope)), 1500);
        let (initial_b, _) = run_poll_for(&raw_b, Some(PulsePriority::Playing(scope)), 1500);
        let target = MixerProbeTarget { index: 150, serial: 1500, sink: 9, pid: 150 };
        let (proven_b, _) = run_poll_for(&raw_b,
            Some(PulsePriority::MixerVisible { scope, targets: vec![target] }), 1500);
        let a = initial.iter().find(|s| s.stream_id == "150").unwrap();
        let b = initial_b.iter().find(|s| s.stream_id == "150").unwrap();
        assert!(!a.app_identity.is_empty() && !b.app_identity.is_empty());
        assert_ne!(a.app_identity, b.app_identity);
        assert_eq!(a.app_name, b.app_name);
        assert_eq!(a.pulse_receipt, b.pulse_receipt, "same probe tuple and unproved birth");
        assert!(b.pulse_receipt.unwrap().track_owner.is_none());
        assert_eq!(initial.len(), 18);
        assert!(initial.iter().find(|s| s.stream_id == "41").unwrap().pulse_receipt.unwrap().track_owner.is_some());
        assert!(initial.iter().find(|s| s.stream_id == "150").unwrap().pulse_receipt.unwrap().track_owner.is_none());

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 900.0));
                    let pane = Rect::from_min_size(egui::pos2(360.0, 40.0), vec2(520.0, 420.0));
                    let mut focus = Focus::default();
                    let mut mixer = Mixer::default();

                    let pub_initial = Publication {
                        owner: Some(scope),
                        backend: StreamBackend::ObservedPulseSinkInput,
                        streams: &initial,
                    };
                    // Scroll down so the late 18th row (#150) is inside the visible viewport.
                    let scroll_down_y = pane.top() - 1800.0 * scale;
                    let ro_probe_id = ReadonlyMixerFocus::row_id(target, scope, &a.app_identity);
                    let replacement_id = ReadonlyMixerFocus::row_id(target, scope, &b.app_identity);
                    assert_ne!(ro_probe_id, replacement_id);

                    let mut draw_at = |mixer: &mut Mixer, latest: Publication<'_>, y: f32, target_focus: Option<Id>, press: bool, delta: i32| {
                        focus.current = target_focus;
                        let mut intent = None;
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                                child.set_clip_rect(pane);
                                let prev = focus.current;
                                focus.begin_drawer(&child, None, press, |_| false, false);
                                let mut rows = DrawerRows {
                                    ui: &child, theme: &theme, focus: &mut focus, clip: pane,
                                    span: Rangef::new(pane.left() + 24.0, pane.right() - 24.0),
                                    y, s: scale, active: true, place: Place::Page, open_style: true,
                                };
                                intent = mixer.draw(&mut rows, Step { item: prev, delta }, Some(latest), true, false);
                            },
                        );
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };

                    // Both explicit scrolled viewport visibility (without focus) and direct
                    // focus collect the bounded read-only probe target, never writing.
                    let expected_target = MixerProbeTarget { index: 150, serial: 1500, sink: 9, pid: 150 };
                    assert!(draw_at(&mut mixer, pub_initial, scroll_down_y, None, true, 1).is_none());
                    assert!(mixer.probe_targets().contains(&expected_target),
                        "scrolled-into-view late unproven row must enter read-only probe targets");
                    assert!(draw_at(&mut mixer, pub_initial, scroll_down_y, Some(ro_probe_id), true, 1).is_none());
                    assert_eq!(mixer.probe_targets().first().copied(), Some(expected_target));

                    // Refresh with MixerVisible priority: strictly <=16 PIDs, game PID 19 STILL
                    // probed first (never preempted), and late browser PID 150 now has birth proof.
                    let (refreshed, order) = run_poll(
                        Some(PulsePriority::MixerVisible { scope, targets: mixer.probe_targets().to_vec() }),
                        1500,
                    );
                    assert_eq!(order.first().map(String::as_str), Some("/proc/19/stat"),
                        "running game birth probe must always precede full-mixer read-only hint");
                    assert_eq!(order.get(1).map(String::as_str), Some("/proc/150/stat"),
                        "focused late visible mixer row must get bounded read-only probe");
                    let probed_browser = refreshed.iter().find(|s| s.stream_id == "150").unwrap();
                    assert_eq!(probed_browser.pulse_receipt.unwrap().track_owner.unwrap().process_start, 1500);
                    assert!(refreshed.iter().find(|s| s.stream_id == "41").unwrap().pulse_receipt.unwrap().track_owner.is_some());

                    // Stale target with changed serial / sink / PID retires and does not hijack budget.
                    for stale in [
                        MixerProbeTarget { serial: 9999, ..expected_target },
                        MixerProbeTarget { sink: 11, ..expected_target },
                        MixerProbeTarget { pid: 151, ..expected_target },
                    ] {
                        let (stale_rows, _) = run_poll(
                            Some(PulsePriority::MixerVisible { scope, targets: vec![stale] }),
                            1500,
                        );
                        assert!(stale_rows.iter().find(|s| s.stream_id == "150").unwrap()
                            .pulse_receipt.unwrap().track_owner.is_none());
                    }

                    // The same identity break also retires focus in the real
                    // scrolled/clipped viewport, without widening the probe budget.
                    let scrolled_b = Publication { streams: &initial_b, ..pub_initial };
                    assert!(draw_at(&mut mixer, scrolled_b, scroll_down_y, Some(ro_probe_id), true, 1).is_none());
                    assert!(mixer.readonly_focus.is_none());
                    assert!(mixer.probe_targets().contains(&expected_target));

                    // First frame when #150 becomes actionable must NOT consume held gesture,
                    // while smoothly handing logical focus to the exact proven row ID.
                    let pub_refreshed = Publication {
                        owner: Some(scope),
                        backend: StreamBackend::ObservedPulseSinkInput,
                        streams: &refreshed,
                    };
                    let browser_id = select_stream(None, pub_refreshed, probed_browser).unwrap().row_id();
                    let mut tall_focus = Focus::default();
                    tall_focus.current = Some(ro_probe_id);
                    let mut tall_mixer = Mixer::default();
                    let tall = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 5000.0));
                    let mut draw_tall = |tall_mixer: &mut Mixer, tall_focus: &mut Focus, latest: Publication<'_>, press: bool, delta: i32, fresh: bool| {
                        let mut intent = None;
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(tall), ..Default::default() },
                            |ui| {
                                if fresh {
                                    stamp_gain_direction(ui.ctx(), delta.signum());
                                }
                                let prev = tall_focus.current;
                                tall_focus.begin_drawer(ui, None, press, |_| false, false);
                                let mut rows = DrawerRows {
                                    ui, theme: &theme, focus: tall_focus, clip: tall,
                                    span: Rangef::new(120.0, 620.0), y: 20.0, s: scale,
                                    active: true, place: Place::Page, open_style: true,
                                };
                                intent = tall_mixer.draw(&mut rows, Step { item: prev, delta }, Some(latest), true, false);
                            },
                        );
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };
                    // Exact same displayed name/tuple with an incompatible typed
                    // identity must retire the old inert anchor before B is proved.
                    let pub_b_readonly = Publication { streams: &initial_b, ..pub_initial };
                    let pub_b_proven = Publication { streams: &proven_b, ..pub_initial };
                    let b_ready = proven_b.iter().find(|s| s.stream_id == "150").unwrap();
                    let b_gain = select_stream(None, pub_b_proven, b_ready).unwrap().row_id();
                    let a_peer = initial.iter().find(|s| s.stream_id == "100").unwrap();
                    let b_peer = proven_b.iter().find(|s| s.stream_id == "100").unwrap();
                    assert_eq!(a_peer.app_name, a.app_name);
                    let peer = select_stream(None, pub_initial, a_peer).unwrap().row_id();
                    assert_eq!(peer, select_stream(None, pub_b_proven, b_peer).unwrap().row_id());

                    let mut replaced = Mixer::default();
                    let mut old_focus = Focus::default();
                    old_focus.current = Some(ro_probe_id);
                    assert!(draw_tall(&mut replaced, &mut old_focus, pub_initial, false, 0, false).is_none());
                    assert_eq!(replaced.readonly_focus.as_ref().map(|old| old.id), Some(ro_probe_id));
                    assert!(draw_tall(&mut replaced, &mut old_focus, pub_initial, false, 1, false).is_none());
                    assert!(draw_tall(&mut replaced, &mut old_focus, pub_b_readonly, true, 1, false).is_none());
                    assert_ne!(old_focus.current, Some(ro_probe_id));
                    assert_ne!(old_focus.current, Some(replacement_id));
                    assert!(!old_focus.exists(ro_probe_id));
                    assert!(old_focus.exists(replacement_id));
                    assert!(replaced.readonly_focus.is_none());
                    assert!(replaced.probe_targets().contains(&target));
                    // A second readonly publication cannot resurrect the old row.
                    assert!(draw_tall(&mut replaced, &mut old_focus, pub_b_readonly, false, 0, false).is_none());
                    assert_ne!(old_focus.current, Some(replacement_id));
                    let held = draw_tall(&mut replaced, &mut old_focus, pub_b_proven, false, 1, false);
                    assert!(held.as_ref().is_none_or(|intent| intent.binding.numeric_id != 150),
                        "the old direction cannot follow an incompatible readonly anchor into B gain");
                    assert_ne!(old_focus.current, Some(b_gain));
                    old_focus.current = Some(peer);
                    assert!(draw_tall(&mut replaced, &mut old_focus, pub_b_proven, false, 0, false).is_none());
                    assert_eq!(old_focus.current, Some(peer), "same-name peer keeps exact row");

                    assert!(draw_tall(&mut tall_mixer, &mut tall_focus, pub_initial, false, 0, false).is_none());
                    assert_eq!(tall_mixer.probe_targets().first().copied(), Some(expected_target));
                    // Transition read-only -> actionable with held delta=1: must NOT write!
                    assert!(draw_tall(&mut tall_mixer, &mut tall_focus, pub_refreshed, false, 1, false).is_none(),
                        "first frame becoming actionable must not consume an old gesture");
                    assert_eq!(tall_focus.current, Some(browser_id));
                    // Continued held repeat and neutral frames must NOT clear the fence.
                    for repeat_delta in [1, 0, 1] {
                        assert!(draw_tall(&mut tall_mixer, &mut tall_focus, pub_refreshed, false, repeat_delta, false).is_none(),
                            "held repeat after read-only probe handoff must not write without fresh edge");
                    }
                    // Next settled frame with fresh delta=1: succeeds!
                    let fresh = draw_tall(&mut tall_mixer, &mut tall_focus, pub_refreshed, false, 1, true).expect("fresh step on newly proved late row");
                    assert_eq!(fresh.authorize(pub_refreshed), Some(("150", TrackChange::Volume(69))));

                    // Reused PID (same daemon_cookie + serial 1500, different birth 9999) has zero write.
                    let (recycled, _) = run_poll(
                        Some(PulsePriority::MixerVisible { scope, targets: vec![expected_target] }),
                        9999,
                    );
                    let pub_recycled = Publication {
                        owner: Some(scope),
                        backend: StreamBackend::ObservedPulseSinkInput,
                        streams: &recycled,
                    };
                    assert!(draw_tall(&mut tall_mixer, &mut tall_focus, pub_recycled, false, 0, false).is_none());
                    assert!(draw_tall(&mut tall_mixer, &mut tall_focus, pub_recycled, false, 1, true).is_none(),
                        "recycled PID on same Pulse node serial must never grant write authority");
                }
            });
        }
    }

    // egui 0.37 derives repeat from its prior keys_down, overwriting the
    // incoming raw event flag. A fixture repeat must follow a real down;
    // an independent edge must contain an actual release followed by down.
    fn fixture_direction_key_edge(key: egui::Key, repeat: bool) -> Vec<Event> {
        let event = |pressed, repeat| Event::Key {
            key, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
        };
        if repeat { vec![event(true, true)] }
        else { vec![event(false, false), event(true, false)] }
    }

    #[test]
    fn m34x_mixer_contact_regions_never_expand_or_share_a_seam() {
        for ppp in [1.0_f32, 1.42, 1.5] {
            let gain = Rect::from_min_max(Pos2::ZERO, egui::pos2(220.0, 64.0 * ppp));
            let mute = Rect::from_min_max(gain.left_bottom(), gain.left_bottom() + vec2(220.0, 48.0 * ppp));
            assert!(gain.intersects(mute), "painted fields intentionally share an inclusive edge");
            let (g, m) = separate_mixer_contact_regions(Some(gain), Some(mute), ppp);
            let (g, m) = (g.unwrap(), m.unwrap());
            let seam = Pos2::new(gain.center().x, gain.bottom());
            assert!(gain.contains_rect(g) && mute.contains_rect(m));
            assert!(g.contains(gain.center()) && m.contains(mute.center()));
            assert!(!g.intersects(m) && !g.contains(seam) && !m.contains(seam));
            let separated = mute.translate(vec2(0.0, 2.0));
            assert_eq!(separate_mixer_contact_regions(Some(gain), Some(separated), ppp), (Some(gain), Some(separated)));
            assert_eq!(separate_mixer_contact_regions(Some(gain), None, ppp), (Some(gain), None));
        }
    }

    #[test]
    fn m34x_egui_direction_fixture_distinguishes_held_repeat_and_independent_edge() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let target = Id::new("synthetic-mixer-direction");
        for (events, expected) in [
            (fixture_direction_key_edge(egui::Key::ArrowRight, false), true),
            (vec![], false),
            (fixture_direction_key_edge(egui::Key::ArrowRight, true), false),
            (fixture_direction_key_edge(egui::Key::ArrowRight, false), true),
        ] {
            let mut seen = false;
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                seen = fresh_gain_direction(ui.ctx(), Step { item: Some(target), delta: 1 });
            });
            textures.finish(&mut output);
            assert_eq!(seen, expected);
        }
    }

    #[test]
    fn w53_m30w_dedicated_gate_fences_sink_reconnect_and_cohort_single_switches() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let raw_a = w37_secure_game_track(41, 74, 19, 38);
        let raw_a_moved = raw_a.replace("Sink: 9\n", "Sink: 11\n");
        let raw_b_moved = w37_secure_game_track(42, 75, 19, 21).replace("Sink: 9\n", "Sink: 11\n");

        let single_orig = hotplug_tracks(&raw_a);
        let single_moved = hotplug_tracks(&raw_a_moved);
        let cohort_moved = hotplug_tracks(&format!("{raw_a_moved}{raw_b_moved}"));

        let pub_orig = w37_live_game(&single_orig);
        let pub_moved = w37_live_game(&single_moved);
        let pub_ab_moved = w37_live_game(&cohort_moved);

        let id_orig = select(Some(42), pub_orig).unwrap().row_id();
        let id_moved = select(Some(42), pub_moved).unwrap().row_id();
        let id_cohort_41 = select_bound(BindingKind::Steam(42), pub_ab_moved, &cohort_moved[0]).unwrap().row_id();
        assert_eq!(id_orig, id_moved, "sink move keeps route-independent logical row_id");
        assert_eq!(id_orig, id_cohort_41, "cohort and single share logical row_id for track 41");
        let fallback_id = Id::new("w53-m30w-fallback-other");

        let key_edge = |repeat| fixture_direction_key_edge(egui::Key::ArrowRight, repeat);

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 960.0));
                    let mut focus = Focus::default();
                    focus.current = Some(id_orig);
                    let mut gate = Gate::default();

                    let mut step_game = |gate: &mut Gate, focus: &mut Focus, latest: Option<Publication<'_>>, delta: i32, fresh: bool, events: Vec<Event>| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut registered = false;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin(ui, None, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: screen,
                                span: Rangef::new(160.0, 790.0), y: 90.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = gate.draw_live_game(&mut rows, Step { item: prev, delta }, 42, latest, true, false);
                            registered = rows.focus.exists(id_orig);
                            rows.focus.end(&[fallback_id], fallback_id);
                        });
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                            w53_frame_texts(output, screen)
                        });
                        (intent, texts, registered)
                    };

                    // 0. Normal first focus without prior gap does not require a fresh stamp.
                    assert!(step_game(&mut gate, &mut focus, Some(pub_orig), 0, false, vec![]).0.is_none());
                    let initial = step_game(&mut gate, &mut focus, Some(pub_orig), 1, false, vec![]).0
                        .expect("normal first-focus step succeeds");
                    assert_eq!(initial.authorize(pub_orig), Some(("41", TrackChange::Volume(43))));
                    // A real key-down while the original row is settled,
                    // before replacing its route, supplies the later repeat.
                    let keyboard_begin = step_game(&mut gate, &mut focus, Some(pub_orig), 1, false, key_edge(false)).0
                        .expect("independent original-route keyboard edge succeeds");
                    assert_eq!(keyboard_begin.authorize(pub_orig), Some(("41", TrackChange::Volume(43))));

                    // 1. Single stream switches sink (9 -> 11) with identical row_id:
                    //    held repeats and neutral delta=0 must NOT write until a fresh edge arrives.
                    for delta in [1, 1, 0, 1, -1, 0, 1] {
                        let (intent, _, registered) = step_game(&mut gate, &mut focus, Some(pub_moved), delta, false, vec![]);
                        assert!(intent.is_none() && registered, "sink move must fence held repeat delta={delta} ({lang:?}, {scale})");
                        assert_eq!(focus.current, Some(id_moved));
                    }
                    assert!(step_game(&mut gate, &mut focus, Some(pub_moved), 1, false, key_edge(true)).0.is_none(),
                        "keyboard auto-repeat is not a fresh direction edge");
                    let moved_ok = step_game(&mut gate, &mut focus, Some(pub_moved), 1, true, vec![]).0
                        .expect("fresh stamped edge after sink switch succeeds");
                    assert_eq!(moved_ok.authorize(pub_moved), Some(("41", TrackChange::Volume(43))));
                    assert!(moved_ok.authorize(pub_orig).is_none());

                    // 2. Link::Reconnecting (`Some -> None -> Some`) with TrackFocusHold preserving focus:
                    //    held repeats on reconnect must NOT write; repeat=false key edge releases fence.
                    let (reconnecting, rec_texts, held_registered) = step_game(&mut gate, &mut focus, None, 1, false, vec![]);
                    assert!(reconnecting.is_none() && held_registered);
                    assert_eq!(focus.current, Some(id_moved), "TrackFocusHold preserves logical slider focus");
                    assert!(rec_texts.iter().any(|s| s == super::super::t!("Cannot read audio output.")));
                    for delta in [1, 1, 0, 1, 0, 1] {
                        assert!(step_game(&mut gate, &mut focus, Some(pub_moved), delta, false, vec![]).0.is_none(),
                            "reconnect recovery must fence held repeat delta={delta} ({lang:?}, {scale})");
                    }
                    assert!(step_game(&mut gate, &mut focus, Some(pub_moved), 1, false, key_edge(true)).0.is_none(),
                        "repeat=true key event cannot clear reconnect fence");
                    let reconnected_ok = step_game(&mut gate, &mut focus, Some(pub_moved), 1, false, key_edge(false)).0
                        .expect("fresh repeat=false key edge clears reconnect fence");
                    assert_eq!(reconnected_ok.authorize(pub_moved), Some(("41", TrackChange::Volume(43))));

                    // 3. Single -> Cohort `[41] -> [41, 42]` on same sink fences held repeats until fresh edge.
                    for delta in [1, 1, 0, 1] {
                        assert!(step_game(&mut gate, &mut focus, Some(pub_ab_moved), delta, false, vec![]).0.is_none(),
                            "single->cohort switch must fence held repeat delta={delta} ({lang:?}, {scale})");
                    }
                    let cohort_ok = step_game(&mut gate, &mut focus, Some(pub_ab_moved), 1, true, vec![]).0
                        .expect("fresh edge on cohort succeeds");
                    assert_eq!(cohort_ok.authorize(pub_ab_moved), Some(("41", TrackChange::Volume(43))));

                    // 4. Cohort -> Single `[41, 42] -> [41]` on same sink fences held repeats until fresh edge.
                    for delta in [1, 1, 0, 1, 0, 1] {
                        assert!(step_game(&mut gate, &mut focus, Some(pub_moved), delta, false, vec![]).0.is_none(),
                            "cohort->single switch must fence held repeat delta={delta} ({lang:?}, {scale})");
                    }
                    let single_ok = step_game(&mut gate, &mut focus, Some(pub_moved), 1, true, vec![]).0
                        .expect("fresh edge after cohort->single switch succeeds");
                    assert_eq!(single_ok.authorize(pub_moved), Some(("41", TrackChange::Volume(43))));
                }
            });
        }
    }

    #[test]
    fn w53_m30w_shortcut_and_mixer_fences_retire_gap_and_late_probe_handoff() {
        let live = Arc::new(AtomicBool::new(true));
        let lease = w33_lease(7, &live);
        let raw_41 = w33_track(41, Some(74), 19, Some(19), 38);
        let raw_41_moved = raw_41.replace("Sink: 9\n", "Sink: 11\n");
        let raw_42_same = w33_track(42, Some(75), 19, Some(19), 21);
        let raw_42_peer = w33_track(42, Some(75), 20, Some(20), 21);

        let sc_single = hotplug_tracks(&raw_41);
        let sc_moved = hotplug_tracks(&raw_41_moved);
        let sc_cohort = hotplug_tracks(&format!("{raw_41}{raw_42_same}"));
        let mix_ab = hotplug_tracks(&format!("{raw_41}{raw_42_peer}"));
        let mix_ab_moved = hotplug_tracks(&format!("{raw_41_moved}{raw_42_peer}"));

        let pub_sc_single = w33_publication(&sc_single);
        let pub_sc_moved = w33_publication(&sc_moved);
        let pub_sc_cohort = w33_publication(&sc_cohort);
        let pub_mix_ab = w33_publication(&mix_ab);
        let pub_mix_moved = w33_publication(&mix_ab_moved);

        let sc_id_41 = select_shortcut(&lease, pub_sc_single).unwrap().row_id();
        let sc_id_42 = select_bound(BindingKind::Shortcut(lease.clone()), pub_sc_cohort, &sc_cohort[1]).unwrap().row_id();
        let mix_id_41 = select_stream(None, pub_mix_ab, &mix_ab[0]).unwrap().row_id();
        let mix_id_42 = select_stream(None, pub_mix_ab, &mix_ab[1]).unwrap().row_id();
        assert_eq!(mix_id_41, select_stream(None, pub_mix_moved, &mix_ab_moved[0]).unwrap().row_id());

        // Late probe fixture: 16 background PIDs + running game + 18th late browser stream (#150).
        let bg: String = (100..116_u32)
            .map(|pid| w33_track(pid, Some(u64::from(pid) * 10), pid, Some(pid), 30).replace("Twin", &format!("Bg-{pid}")))
            .collect();
        let game = w37_secure_game_track(41, 74, 19, 45);
        let browser = w33_track(150, Some(1500), 150, Some(150), 64).replace("Twin", "Late Browser");
        let raw_late = format!("{bg}{game}{browser}\t\tapplication.id = \"fixture.late.A\"\n");
        let raw_late_b = raw_late.replace("fixture.late.A", "fixture.late.B");
        let late_scope = w15_owner();
        let poll_late_for = |raw: &str, priority: Option<PulsePriority>| {
            observe_pulse_tracks(&mut |tool, args| match (tool, args) {
                ("pactl", ["info"]) => Some(W15_INFO.into()),
                ("pactl", ["list", "sinks"]) => Some(W15_SINK.into()),
                ("pactl", ["list", "sink-inputs"]) => Some(raw.to_owned()),
                ("/usr/bin/cat", [path]) => {
                    let pid = path.strip_prefix("/proc/")?.strip_suffix("/stat")?.parse::<u32>().ok()?;
                    let birth = match pid { 19 => 732, 150 => 1500, p => u64::from(p) + 500 };
                    Some(w15_start(pid, birth))
                }
                _ => None,
            }, priority).unwrap()
        };
        let poll_late = |priority| poll_late_for(&raw_late, priority);
        let late_initial = poll_late(Some(PulsePriority::Playing(late_scope)));
        let late_initial_b = poll_late_for(&raw_late_b, Some(PulsePriority::Playing(late_scope)));
        let late_target = MixerProbeTarget { index: 150, serial: 1500, sink: 9, pid: 150 };
        let late_refreshed = poll_late(Some(PulsePriority::MixerVisible { scope: late_scope, targets: vec![late_target] }));
        let pub_late_init = Publication { owner: Some(late_scope), backend: StreamBackend::ObservedPulseSinkInput, streams: &late_initial };
        let pub_late_ready = Publication { owner: Some(late_scope), backend: StreamBackend::ObservedPulseSinkInput, streams: &late_refreshed };
        let late_refreshed_b = poll_late_for(&raw_late_b,
            Some(PulsePriority::MixerVisible { scope: late_scope, targets: vec![late_target] }));
        let pub_late_b = Publication { streams: &late_initial_b, ..pub_late_init };
        let pub_late_ready_b = Publication { streams: &late_refreshed_b, ..pub_late_init };
        let late_a = late_initial.iter().find(|s| s.stream_id == "150").unwrap();
        let late_b = late_initial_b.iter().find(|s| s.stream_id == "150").unwrap();
        assert_ne!(late_a.app_identity, late_b.app_identity);
        assert_eq!(late_a.pulse_receipt, late_b.pulse_receipt);
        let ro_probe_id = ReadonlyMixerFocus::row_id(late_target, late_scope, &late_a.app_identity);
        let ro_probe_b = ReadonlyMixerFocus::row_id(late_target, late_scope, &late_b.app_identity);
        let browser_id = select_stream(None, pub_late_ready, late_refreshed.iter().find(|s| s.stream_id == "150").unwrap()).unwrap().row_id();
        let browser_b_id = select_stream(None, pub_late_ready_b, late_refreshed_b.iter().find(|s| s.stream_id == "150").unwrap()).unwrap().row_id();

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 1200.0));
                    let tall = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 5000.0));

                    // --- Part A: Shortcut single + cohort ---
                    let mut sc_focus = Focus::default();
                    sc_focus.current = Some(sc_id_41);
                    let mut sc_gate = Gate::default();
                    let mut step_shortcut = |gate: &mut Gate, focus: &mut Focus, latest: Option<Publication<'_>>, delta: i32, fresh: bool| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin(ui, None, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: screen,
                                span: Rangef::new(160.0, 790.0), y: 90.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = gate.draw_live_shortcut(&mut rows, Step { item: prev, delta }, Some(&lease), latest, true, false);
                            rows.focus.end(&[sc_id_41], sc_id_41);
                        });
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };

                    // First normal Shortcut focus works without stamp.
                    assert!(step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_single), 0, false).is_none());
                    assert_eq!(
                        step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_single), 1, false)
                            .expect("initial shortcut step").authorize(pub_sc_single),
                        Some(("41", TrackChange::Volume(43)))
                    );

                    // Shortcut disconnect (`None -> Some`): held repeats fenced until fresh edge.
                    assert!(step_shortcut(&mut sc_gate, &mut sc_focus, None, 1, false).is_none());
                    assert_eq!(sc_focus.current, Some(sc_id_41));
                    for delta in [1, 1, 0, 1] {
                        assert!(step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_single), delta, false).is_none());
                    }
                    assert_eq!(
                        step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_single), 1, true)
                            .expect("fresh shortcut step after gap").authorize(pub_sc_single),
                        Some(("41", TrackChange::Volume(43)))
                    );

                    // Shortcut retire_route_gestures + sink move.
                    sc_gate.retire_route_gestures();
                    for delta in [1, 1, 0, 1] {
                        assert!(step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_moved), delta, false).is_none());
                    }
                    assert_eq!(
                        step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_moved), 1, true)
                            .expect("fresh shortcut step after route retire").authorize(pub_sc_moved),
                        Some(("41", TrackChange::Volume(43)))
                    );

                    // Shortcut single -> cohort -> retire_track_route(42) -> cohort -> single.
                    for delta in [1, 1, 0, 1] {
                        assert!(step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_cohort), delta, false).is_none());
                    }
                    assert_eq!(
                        step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_cohort), 1, true)
                            .expect("fresh shortcut cohort step").authorize(pub_sc_cohort),
                        Some(("41", TrackChange::Volume(43)))
                    );
                    sc_gate.retire_track_route(42);
                    sc_focus.current = Some(sc_id_42);
                    for delta in [1, 1, 0, 1] {
                        assert!(step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_cohort), delta, false).is_none(),
                            "retired shortcut cohort member #42 must require fresh direction");
                    }
                    assert_eq!(
                        step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_cohort), 1, true)
                            .expect("fresh step on retired shortcut member #42").authorize(pub_sc_cohort),
                        Some(("42", TrackChange::Volume(26)))
                    );
                    sc_focus.current = Some(sc_id_41);
                    for delta in [1, 1, 0, 1] {
                        assert!(step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_single), delta, false).is_none(),
                            "shortcut cohort->single must fence held repeats");
                    }
                    assert_eq!(
                        step_shortcut(&mut sc_gate, &mut sc_focus, Some(pub_sc_single), 1, true)
                            .expect("fresh step after shortcut cohort->single").authorize(pub_sc_single),
                        Some(("41", TrackChange::Volume(43)))
                    );
                    drop(step_shortcut);

                    // --- Part B: Mixer route retire, track retire, disconnect, sink move, and late probe handoff ---
                    let mut mix_focus = Focus::default();
                    mix_focus.current = Some(mix_id_41);
                    let mut mixer = Mixer::default();
                    let mut step_mixer = |m: &mut Mixer, focus: &mut Focus, rect: Rect, latest: Option<Publication<'_>>, delta: i32, fresh: bool| {
                        let mut raw = egui::RawInput { screen_rect: Some(rect), ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: rect,
                                span: Rangef::new(160.0, 790.0), y: 20.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = m.draw(&mut rows, Step { item: prev, delta }, latest, true, false);
                        });
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };

                    // First normal Mixer focus works without stamp.
                    assert!(step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), 0, false).is_none());
                    assert_eq!(
                        step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), 1, false)
                            .expect("initial mixer step").authorize(pub_mix_ab),
                        Some(("41", TrackChange::Volume(43)))
                    );

                    // Global retire_route_gestures fences Mixer until fresh edge.
                    mixer.retire_route_gestures();
                    for delta in [1, 1, 0, 1] {
                        assert!(step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), delta, false).is_none());
                    }
                    assert_eq!(
                        step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), 1, true)
                            .expect("fresh mixer step after retire_route_gestures").authorize(pub_mix_ab),
                        Some(("41", TrackChange::Volume(43)))
                    );

                    // Per-track retire_track_route(41) fences #41 while leaving untouched peer #42 actionable.
                    mixer.retire_track_route(41);
                    mix_focus.current = Some(mix_id_42);
                    assert_eq!(
                        step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), 1, false)
                            .expect("untouched mixer peer #42 remains immediately actionable").authorize(pub_mix_ab),
                        Some(("42", TrackChange::Volume(26)))
                    );
                    mix_focus.current = Some(mix_id_41);
                    for delta in [1, 1, 0, 1] {
                        assert!(step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), delta, false).is_none(),
                            "retired mixer track #41 must remain fenced until fresh edge");
                    }
                    assert_eq!(
                        step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), 1, true)
                            .expect("fresh mixer step on retired #41").authorize(pub_mix_ab),
                        Some(("41", TrackChange::Volume(43)))
                    );

                    // Mixer disconnect (`publication = None`) and direct sink switch (9 -> 11).
                    assert!(step_mixer(&mut mixer, &mut mix_focus, screen, None, 1, false).is_none());
                    for delta in [1, 1, 0, 1] {
                        assert!(step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), delta, false).is_none());
                    }
                    assert_eq!(
                        step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_ab), 1, true)
                            .expect("fresh mixer step after disconnect").authorize(pub_mix_ab),
                        Some(("41", TrackChange::Volume(43)))
                    );
                    for delta in [1, 1, 0, 1] {
                        assert!(step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_moved), delta, false).is_none(),
                            "in-place mixer sink move must fence held repeats");
                    }
                    let mix_moved_ok = step_mixer(&mut mixer, &mut mix_focus, screen, Some(pub_mix_moved), 1, true)
                        .expect("fresh mixer step after sink move");
                    assert_eq!(mix_moved_ok.authorize(pub_mix_moved), Some(("41", TrackChange::Volume(43))));
                    assert!(mix_moved_ok.authorize(pub_mix_ab).is_none());

                    // A native per-track callback retires the already focused
                    // readonly anchor before it can register B or promote its gain.
                    let mut retired = Mixer::default();
                    let mut retired_focus = Focus::default();
                    retired_focus.current = Some(ro_probe_id);
                    assert!(step_mixer(&mut retired, &mut retired_focus, tall, Some(pub_late_init), 0, false).is_none());
                    retired.retire_track_route(150);
                    assert_eq!(retired.retired_readonly_id, Some(ro_probe_id));
                    assert!(step_mixer(&mut retired, &mut retired_focus, tall, Some(pub_late_b), 1, false).is_none());
                    assert_ne!(retired_focus.current, Some(ro_probe_id));
                    assert_ne!(retired_focus.current, Some(ro_probe_b));
                    assert!(retired.readonly_focus.is_none());
                    assert!(step_mixer(&mut retired, &mut retired_focus, tall, Some(pub_late_b), 0, false).is_none());
                    let held = step_mixer(&mut retired, &mut retired_focus, tall, Some(pub_late_ready_b), 1, false);
                    assert!(held.as_ref().is_none_or(|intent| intent.binding.numeric_id != 150));
                    assert_ne!(retired_focus.current, Some(browser_b_id));
                    assert!(retired.retired_readonly_id.is_none());

                    // Even if A reappeared before the first next paint, a route
                    // explicitly retired by the host cannot re-register old focus.
                    let mut returned = Mixer::default();
                    let mut returned_focus = Focus::default();
                    returned_focus.current = Some(ro_probe_id);
                    assert!(step_mixer(&mut returned, &mut returned_focus, tall, Some(pub_late_init), 0, false).is_none());
                    returned.retire_track_route(150);
                    assert!(step_mixer(&mut returned, &mut returned_focus, tall, Some(pub_late_init), 1, false).is_none());
                    assert_ne!(returned_focus.current, Some(ro_probe_id));
                    assert!(returned.readonly_focus.is_none());

                    // Late read-only probe focus handoff -> actionable fences held repeats until fresh edge.
                    let mut late_mixer = Mixer::default();
                    let mut late_focus = Focus::default();
                    late_focus.current = Some(ro_probe_id);
                    assert!(step_mixer(&mut late_mixer, &mut late_focus, tall, Some(pub_late_init), 0, false).is_none());
                    assert_eq!(late_mixer.probe_targets().first().copied(), Some(late_target));
                    for delta in [1, 1, 0, 1, 0, 1] {
                        assert!(step_mixer(&mut late_mixer, &mut late_focus, tall, Some(pub_late_ready), delta, false).is_none(),
                            "late readonly->actionable handoff must reject held repeat delta={delta} ({lang:?}, {scale})");
                        assert_eq!(late_focus.current, Some(browser_id));
                    }
                    assert_eq!(
                        step_mixer(&mut late_mixer, &mut late_focus, tall, Some(pub_late_ready), 1, true)
                            .expect("fresh step after late probe handoff").authorize(pub_late_ready),
                        Some(("150", TrackChange::Volume(69)))
                    );
                }
            });
        }
    }

    #[test]
    fn w53_m44b_mixer_endpoint_deduplicates_unchanged_touch_proposals() {
        for (endpoint, middle) in [(0, 5), (100, 95)] {
            let mut contact = MixerGainEndpoint::default();
            // Observed baseline remains stale through multiple distinct
            // positions that all map to exactly the same endpoint.
            assert_eq!(contact.filter(Some(endpoint), Some(middle)), Some(endpoint));
            contact.record(endpoint);
            assert_eq!(contact.filter(Some(endpoint), Some(middle)), None);
            // A current readback of the same endpoint is also a no-op.
            assert_eq!(contact.filter(None, Some(endpoint)), None);
            assert_eq!(contact.filter(Some(endpoint), Some(middle)), None);
            // Leaving the endpoint works even if the middle point matches
            // the confirmed value, so there was nothing to write there.
            assert_eq!(contact.filter(None, Some(middle)), None);
            assert_eq!(contact.filter(Some(endpoint), Some(middle)), Some(endpoint));
            contact.record(endpoint);
            contact = MixerGainEndpoint::default();
            assert_eq!(contact.filter(Some(endpoint), Some(middle)), Some(endpoint));
        }
    }

    #[test]
    fn w53_m44b_mixer_live_bounds_touch_and_blur_keep_exact_focus() {
        use egui::{Key, TouchDeviceId, TouchId, TouchPhase};
        let sampled = |a, b| w33_observed(&format!(
            "{}{}", w33_track(41, Some(74), 19, Some(19), a),
            w33_track(42, Some(75), 20, Some(20), b),
        ));
        let original = sampled(5, 95);
        let confirmed = sampled(0, 100);
        let before = w33_publication(&original);
        let at_bounds = w33_publication(&confirmed);
        let a = select_stream(None, before, &original[0]).unwrap().row_id();
        let b = select_stream(None, before, &original[1]).unwrap().row_id();
        assert_ne!(a, b);
        let touch = |phase, pos| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None,
        };
        let button = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42, 1.5] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 900.0));
                    let pane = Rect::from_min_size(egui::pos2(400.0, 32.0), vec2(480.0, 740.0));
                    let mut mixer = Mixer::default();
                    let mut focus = Focus::default();
                    focus.current = Some(a);
                    let mut time = 0.0;
                    let mut draw = |mixer: &mut Mixer, focus: &mut Focus, latest: Publication<'_>,
                                    focused, delta, moved_to, events: Vec<Event>| {
                        time += 0.05;
                        let mut raw = egui::RawInput {
                            screen_rect: Some(screen), time: Some(time), focused, events,
                            ..Default::default()
                        };
                        let root = raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
                        root.native_pixels_per_point = Some(scale);
                        root.focused = Some(focused);
                        let mut intent = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                            child.set_clip_rect(pane);
                            let prior = focus.current;
                            focus.begin_drawer(&child, None, false, |_| false, false);
                            if let Some(id) = moved_to {
                                focus.redirect_direction(id);
                            }
                            let mut rows = DrawerRows {
                                ui: &child, theme: &theme, focus, clip: pane,
                                span: Rangef::new(pane.left() + 24.0, pane.right() - 24.0),
                                y: pane.top() + 36.0, s: scale, active: true,
                                place: Place::Page, open_style: true,
                            };
                            intent = mixer.draw(&mut rows, Step { item: prior, delta }, Some(latest), true, false);
                            rows.focus.end(&[a, b], a);
                        });
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                            w53_frame_texts(output, pane)
                        });
                        (intent, texts)
                    };

                    assert!(draw(&mut mixer, &mut focus, before, true, 0, None, vec![]).0.is_none());
                    let a_rect = mixer.rows[&41].gain_rect.unwrap();
                    let b_rect = mixer.rows[&42].gain_rect.unwrap();
                    let left = |offset| Pos2::new(a_rect.left() + offset, a_rect.center().y);
                    let right = Pos2::new(b_rect.right() - 2.0, b_rect.center().y);

                    // Touch wins the frame over the opposite direction.
                    let set_zero = draw(&mut mixer, &mut focus, before, true, 1, None, vec![
                        touch(TouchPhase::Start, left(3.0)), Event::PointerMoved(left(3.0)),
                        button(left(3.0), true),
                    ]).0.expect("the owned touch can set the lower endpoint");
                    assert_eq!(set_zero.authorize(before), Some(("41", TrackChange::Volume(0))));
                    assert_eq!(focus.current, Some(a));

                    // A separately delivered motion with a stale publication
                    // is still the same clamped target, not a second write.
                    assert!(draw(&mut mixer, &mut focus, before, true, 1, None, vec![
                        touch(TouchPhase::Move, left(7.0)), Event::PointerMoved(left(7.0)),
                    ]).0.is_none());
                    assert!(draw(&mut mixer, &mut focus, before, true, 0, None, vec![
                        touch(TouchPhase::Move, right), Event::PointerMoved(right),
                    ]).0.is_none(), "an old finger cannot become the other track's command");
                    assert_eq!(focus.current, Some(a), "an unowned endpoint cannot steal focus");
                    assert!(draw(&mut mixer, &mut focus, before, true, 0, None, vec![
                        touch(TouchPhase::End, right), button(right, false), Event::PointerGone,
                    ]).0.is_none());

                    let (lower, texts) = draw(&mut mixer, &mut focus, at_bounds, true, -1, None, vec![]);
                    assert!(lower.is_none(), "outward repeat must not write 0 again");
                    assert!(texts.iter().any(|s| s == "0%") && texts.iter().any(|s| s == "100%"));

                    // Change current track. A step issued with A as the
                    // previous focus cannot spill into B on the switch frame.
                    assert!(draw(&mut mixer, &mut focus, before, true, -1, Some(b), vec![]).0.is_none());
                    assert_eq!(focus.current, Some(b));
                    assert!(draw(&mut mixer, &mut focus, at_bounds, true, 1, None, vec![]).0.is_none(),
                        "outward repeat must not write 100 again");
                    let inward = draw(&mut mixer, &mut focus, at_bounds, true, -1, None, vec![])
                        .0.expect("upper endpoint still accepts an inward direction");
                    assert_eq!(inward.authorize(at_bounds), Some(("42", TrackChange::Volume(95))));
                    assert!(inward.authorize(before).is_none(), "queued relative gain is bound to the painted sample");

                    let (blurred, texts) = draw(&mut mixer, &mut focus, at_bounds, false, -1,
                        None, vec![Event::WindowFocused(false)]);
                    assert!(blurred.is_none() && !inward.active() && !mixer.owns_receipt(&inward));
                    assert!(texts.iter().any(|s| s == "100%"), "blur retains the known readback");
                    assert_eq!(focus.current, Some(b));
                    // egui clears keys_down on blur. Press Left on the refocus
                    // paint (which only rebinds B), so the next press is a real
                    // held repeat rather than the first down in this window.
                    let regain = vec![
                        Event::WindowFocused(true),
                        Event::Key { key: Key::ArrowLeft, physical_key: None, pressed: true,
                            repeat: false, modifiers: Modifiers::NONE },
                    ];
                    assert!(draw(&mut mixer, &mut focus, at_bounds, true, -1, None, regain).0.is_none());
                    assert!(draw(&mut mixer, &mut focus, at_bounds, true, -1, None, vec![]).0.is_none());
                    assert!(draw(&mut mixer, &mut focus, at_bounds, true, -1,
                        None, fixture_direction_key_edge(Key::ArrowLeft, true)).0.is_none());
                    let restored = draw(&mut mixer, &mut focus, at_bounds, true, -1,
                        None, fixture_direction_key_edge(Key::ArrowLeft, false))
                        .0.expect("a real new direction edge can edit the still-visible track");
                    assert_eq!(restored.authorize(at_bounds), Some(("42", TrackChange::Volume(95))));
                    assert_eq!(focus.current, Some(b));

                    // A new contact on B can reach its upper endpoint once
                    // even if the held direction is trying to go inward.
                    let set_max = draw(&mut mixer, &mut focus, before, true, -1, None, vec![
                        touch(TouchPhase::Start, right), Event::PointerMoved(right), button(right, true),
                    ]).0.expect("a new contact can set the other track's endpoint");
                    assert_eq!(set_max.authorize(before), Some(("42", TrackChange::Volume(100))));
                    assert_eq!(focus.current, Some(b));
                    let still_max = Pos2::new(right.x - 4.0, right.y);
                    assert!(draw(&mut mixer, &mut focus, before, true, -1, None, vec![
                        touch(TouchPhase::Move, still_max), Event::PointerMoved(still_max),
                    ]).0.is_none());
                    assert!(draw(&mut mixer, &mut focus, before, true, -1, None, vec![
                        touch(TouchPhase::End, still_max), button(still_max, false), Event::PointerGone,
                    ]).0.is_none());
                    mixer.reset();
                    assert!(!restored.active() && !mixer.owns_receipt(&restored));
                    assert!(!set_max.active() && !mixer.owns_receipt(&set_max));
                }
            });
        }
    }

    #[test]
    fn w53_m30w_mixer_pointer_and_touch_contact_eviction() {
        use egui::{TouchDeviceId, TouchId, TouchPhase};
        let raw_41 = w33_track(41, Some(74), 19, Some(19), 38);
        let streams = w33_observed(&raw_41);
        let latest = w33_publication(&streams);

        let mouse_down = |pos| vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        ];
        let mouse_up = |pos| vec![
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ];
        let touch_ev = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
        };
        let touch_start = |id, pos| vec![
            touch_ev(id, TouchPhase::Start, pos),
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        ];
        let touch_move = |id, pos| vec![
            touch_ev(id, TouchPhase::Move, pos),
            Event::PointerMoved(pos),
        ];
        let touch_end = |id, pos| vec![
            touch_ev(id, TouchPhase::End, pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
            Event::PointerGone,
        ];

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 960.0));
                    let pane = Rect::from_min_size(egui::pos2(360.0, 40.0), vec2(520.0, 760.0));
                    let mut focus = Focus::default();
                    let mut mixer = Mixer::default();
                    let mut time = 1.0_f64;

                    let mut run = |mixer: &mut Mixer, focused: bool, events: Vec<Event>| {
                        time += 0.05;
                        let mut raw = egui::RawInput {
                            screen_rect: Some(screen),
                            focused,
                            time: Some(time),
                            events,
                            ..Default::default()
                        };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                            child.set_clip_rect(pane);
                            let prev = focus.current;
                            focus.begin(&child, None, false);
                            let mut rows = DrawerRows {
                                ui: &child, theme: &theme, focus: &mut focus, clip: pane,
                                span: Rangef::new(pane.left() + 24.0, pane.right() - 24.0),
                                y: pane.top() + 48.0, s: scale, active: true,
                                place: Place::Page, open_style: true,
                            };
                            intent = mixer.draw(&mut rows, Step { item: prev, delta: 0 }, Some(latest), true, false);
                        });
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };

                    // Settle row and inspect real painted slider & mute rectangles.
                    assert!(run(&mut mixer, true, vec![]).is_none());
                    let gain_rect = mixer.rows[&41].gain_rect.expect("visible gain slider");
                    let mute_rect = mixer.rows[&41].mute_rect.expect("visible mute button");
                    assert!(!gain_rect.intersects(mute_rect));
                    let gain_at = |x: f32| Pos2::new(gain_rect.left() + gain_rect.width() * x, gain_rect.center().y);
                    let gain_out = Pos2::new(gain_rect.center().x, gain_rect.top() - 24.0);
                    let mute_in = mute_rect.center();
                    let mute_out = Pos2::new(mute_rect.center().x, mute_rect.bottom() + 24.0);

                    // The drawn fields can meet exactly, but inclusive
                    // pointer admission must never share that seam.
                    let seam = Pos2::new(gain_rect.center().x, (gain_rect.bottom() + mute_rect.top()) * 0.5);
                    assert!(!gain_rect.contains(seam) && !mute_rect.contains(seam));
                    assert!(run(&mut mixer, true, mouse_down(seam)).is_none());
                    assert!(!mixer.rows[&41].pointer_owner && !mixer.rows[&41].mute_pointer_owner);
                    assert!(run(&mut mixer, true, mouse_up(seam)).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // --- Slider A: Mouse drag out of gain_rect then back inside without lifting ---
                    let pressed = run(&mut mixer, true, mouse_down(gain_at(0.55)))
                        .expect("fresh mouse press on slider writes");
                    assert!(matches!(pressed.authorize(latest), Some(("41", TrackChange::Volume(_)))));
                    assert!(mixer.rows[&41].pointer_owner);
                    let dragged = run(&mut mixer, true, vec![Event::PointerMoved(gain_at(0.68))])
                        .expect("in-bounds mouse drag writes");
                    assert!(matches!(dragged.authorize(latest), Some(("41", TrackChange::Volume(_)))));
                    assert!(run(&mut mixer, true, vec![Event::PointerMoved(gain_out)]).is_none());
                    assert!(!mixer.rows[&41].pointer_owner,
                        "dragging mouse outside gain_rect must immediately clear pointer_owner");
                    assert!(run(&mut mixer, true, vec![Event::PointerMoved(gain_at(0.82))]).is_none(),
                        "dragging back inside without releasing must never resume volume writes");
                    assert!(!mixer.rows[&41].pointer_owner);
                    assert!(run(&mut mixer, true, mouse_up(gain_at(0.82))).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // --- Slider B: Touch contact binding, real motion requirement, 2nd finger & Cancel eviction ---
                    let t_press = run(&mut mixer, true, touch_start(1, gain_at(0.55)))
                        .expect("fresh touch press on slider writes");
                    assert!(matches!(t_press.authorize(latest), Some(("41", TrackChange::Volume(_)))));
                    assert!(mixer.rows[&41].pointer_owner);
                    // Forged PointerMoved without matching TouchPhase::Move cannot write for a Touch contact.
                    assert!(run(&mut mixer, true, vec![Event::PointerMoved(gain_at(0.64))]).is_none(),
                        "touch drag continuation requires a real TouchPhase::Move event");
                    // Real TouchPhase::Move writes.
                    let t_drag = run(&mut mixer, true, touch_move(1, gain_at(0.70)))
                        .expect("real touch move on bound contact writes");
                    assert!(matches!(t_drag.authorize(latest), Some(("41", TrackChange::Volume(_)))));
                    // Second finger evicts immediately; finger 1 cannot continue dragging.
                    assert!(run(&mut mixer, true, vec![touch_ev(2, TouchPhase::Start, gain_at(0.78))]).is_none());
                    assert!(!mixer.rows[&41].pointer_owner, "second finger must clear slider pointer_owner");
                    assert!(run(&mut mixer, true, touch_move(1, gain_at(0.84))).is_none(),
                        "original finger cannot resume after multi-touch eviction");
                    assert!(run(&mut mixer, true, touch_end(1, gain_at(0.84))).is_none());
                    // End the other synthetic contact too; a neutral pointer
                    // frame cannot itself declare that second finger lifted.
                    assert!(run(&mut mixer, true, vec![touch_ev(2, TouchPhase::End, gain_at(0.78))]).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // TouchPhase::Cancel alone (while primary is still down) evicts slider immediately.
                    assert!(run(&mut mixer, true, touch_start(3, gain_at(0.58))).is_some());
                    assert!(mixer.rows[&41].pointer_owner);
                    assert!(run(&mut mixer, true, vec![touch_ev(3, TouchPhase::Cancel, gain_at(0.58))]).is_none());
                    assert!(!mixer.rows[&41].pointer_owner, "TouchPhase::Cancel must clear slider pointer_owner");
                    assert!(run(&mut mixer, true, touch_move(3, gain_at(0.76))).is_none());
                    assert!(run(&mut mixer, true, touch_end(3, gain_at(0.76))).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // --- Slider C: WindowFocused(false) & PointerGone evict slider immediately ---
                    assert!(run(&mut mixer, true, mouse_down(gain_at(0.55))).is_some());
                    assert!(mixer.rows[&41].pointer_owner);
                    assert!(run(&mut mixer, false, vec![Event::WindowFocused(false)]).is_none());
                    assert!(!mixer.rows[&41].pointer_owner, "WindowFocused(false) must clear slider pointer_owner");
                    assert!(run(&mut mixer, true, vec![Event::WindowFocused(true), Event::PointerMoved(gain_at(0.76))]).is_none());
                    assert!(run(&mut mixer, true, mouse_up(gain_at(0.76))).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    assert!(run(&mut mixer, true, mouse_down(gain_at(0.55))).is_some());
                    assert!(mixer.rows[&41].pointer_owner);
                    assert!(run(&mut mixer, true, vec![Event::PointerGone]).is_none());
                    assert!(!mixer.rows[&41].pointer_owner, "PointerGone must clear slider pointer_owner");
                    assert!(run(&mut mixer, true, vec![Event::PointerMoved(gain_at(0.76))]).is_none());
                    assert!(run(&mut mixer, true, mouse_up(gain_at(0.76))).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // --- Mute A: Mouse drag out -> back in + release, blur, PointerGone, and valid Mouse click ---
                    assert!(run(&mut mixer, true, mouse_down(mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    assert!(run(&mut mixer, true, vec![Event::PointerMoved(mute_out)]).is_none());
                    assert!(!mixer.rows[&41].mute_pointer_owner,
                        "dragging mouse outside mute_rect must immediately clear mute_pointer_owner");
                    assert!(run(&mut mixer, true, vec![Event::PointerMoved(mute_in)]).is_none());
                    assert!(run(&mut mixer, true, mouse_up(mute_in)).is_none(),
                        "releasing back over mute_rect after dragging out must not toggle mute");
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    assert!(run(&mut mixer, true, mouse_down(mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    assert!(run(&mut mixer, false, vec![Event::WindowFocused(false)]).is_none());
                    assert!(!mixer.rows[&41].mute_pointer_owner, "WindowFocused(false) must clear mute_pointer_owner");
                    assert!(run(&mut mixer, true, vec![Event::WindowFocused(true), Event::PointerButton {
                        pos: mute_in, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE,
                    }]).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    assert!(run(&mut mixer, true, mouse_down(mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    assert!(run(&mut mixer, true, vec![Event::PointerGone]).is_none());
                    assert!(!mixer.rows[&41].mute_pointer_owner, "PointerGone must clear mute_pointer_owner");
                    assert!(run(&mut mixer, true, vec![Event::PointerMoved(mute_in), Event::PointerButton {
                        pos: mute_in, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE,
                    }]).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // Valid Mouse click inside mute_rect still toggles mute cleanly.
                    assert!(run(&mut mixer, true, mouse_down(mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    let m_click = run(&mut mixer, true, mouse_up(mute_in))
                        .expect("valid mouse press+release on mute button writes");
                    assert_eq!(m_click.authorize(latest), Some(("41", TrackChange::Mute { was: false, set: true })));
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // --- Mute B: Touch multi-finger, Cancel, drag-out eviction, and valid Touch tap ---
                    assert!(run(&mut mixer, true, touch_start(10, mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    assert!(run(&mut mixer, true, vec![touch_ev(11, TouchPhase::Start, mute_in)]).is_none());
                    assert!(!mixer.rows[&41].mute_pointer_owner, "second finger must clear mute_pointer_owner");
                    assert!(run(&mut mixer, true, touch_end(10, mute_in)).is_none(),
                        "release after multi-touch eviction must not toggle mute");
                    assert!(run(&mut mixer, true, vec![touch_ev(11, TouchPhase::End, mute_in)]).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    assert!(run(&mut mixer, true, touch_start(12, mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    assert!(run(&mut mixer, true, vec![touch_ev(12, TouchPhase::Cancel, mute_in)]).is_none());
                    assert!(!mixer.rows[&41].mute_pointer_owner, "TouchPhase::Cancel must clear mute_pointer_owner");
                    assert!(run(&mut mixer, true, touch_end(12, mute_in)).is_none(),
                        "release after TouchPhase::Cancel must not toggle mute");
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    assert!(run(&mut mixer, true, touch_start(13, mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    assert!(run(&mut mixer, true, touch_move(13, mute_out)).is_none());
                    assert!(!mixer.rows[&41].mute_pointer_owner, "touch dragging outside mute_rect must evict");
                    assert!(run(&mut mixer, true, touch_move(13, mute_in)).is_none());
                    assert!(run(&mut mixer, true, touch_end(13, mute_in)).is_none());
                    assert!(run(&mut mixer, true, vec![]).is_none());

                    // Valid Touch tap (with trailing PointerGone after TouchPhase::End) toggles mute cleanly.
                    assert!(run(&mut mixer, true, touch_start(14, mute_in)).is_none());
                    assert!(mixer.rows[&41].mute_pointer_owner);
                    let t_tap = run(&mut mixer, true, touch_end(14, mute_in))
                        .expect("valid touch tap on mute button writes");
                    assert_eq!(t_tap.authorize(latest), Some(("41", TrackChange::Mute { was: false, set: true })));
                }
            });
        }
    }

    #[test]
    fn w53_m31u_restart_and_ambiguous_bounce_fence_held_gamepad_repeats() {
        let scope_rev1 = AudioScope { account: 17, login: 5, playing: Some(42), playing_revision: 1 };
        let scope_rev2 = AudioScope { playing_revision: 2, ..scope_rev1 };
        let tracks_rev1 = w33_observed(&w37_secure_game_track(41, 74, 19, 38));
        let tracks_rev2 = w33_observed(&w37_secure_game_track(41, 88, 20, 44));
        let pub_rev1 = Publication {
            owner: Some(scope_rev1),
            backend: StreamBackend::ObservedPulseSinkInput,
            streams: &tracks_rev1,
        };
        let pub_rev2 = Publication {
            owner: Some(scope_rev2),
            backend: StreamBackend::ObservedPulseSinkInput,
            streams: &tracks_rev2,
        };
        let launch_rev1 = SteamLaunch { scope: scope_rev1, app: 42, process: (19, 732) };
        let launch_rev2 = SteamLaunch { scope: scope_rev2, app: 42, process: (20, 733) };
        let id_rev1 = select(Some(42), pub_rev1).unwrap().row_id();
        let id_rev2 = select(Some(42), pub_rev2).unwrap().row_id();
        assert_ne!(id_rev1, id_rev2);

        let sc_tracks_7 = w33_observed(&w33_track(41, Some(74), 19, Some(19), 38));
        let sc_tracks_8 = w33_observed(&w33_track(41, Some(88), 20, Some(20), 52));
        let pub_sc_7 = w33_publication(&sc_tracks_7);
        let pub_sc_8 = w33_publication(&sc_tracks_8);

        let mix_id_1 = select_stream(None, pub_rev1, &tracks_rev1[0]).unwrap().row_id();
        let mix_id_2 = select_stream(None, pub_rev2, &tracks_rev2[0]).unwrap().row_id();
        assert_ne!(mix_id_1, mix_id_2);

        let key_edge = fixture_direction_key_edge;
        let unused_fallback = Id::new("w53-m31u-unused-fallback");

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 960.0));

                    // --- Part 1: Steam same-game restart (playing_revision 1 -> 2) & Steam->Ambiguous->Steam ---
                    let mut launch_guard = Some(SyntheticLaunch::new(launch_rev1));
                    let mut focus = Focus::default();
                    focus.current = Some(id_rev1);
                    let mut gate = Gate::default();
                    // Idle pre-display retire must not arm the gap fence on first launch.
                    gate.retire_steam_launch();
                    assert!(!gate.fresh_direction_after_gap);

                    let step_game = |textures: &mut FrameTextures,
                                     gate: &mut Gate,
                                     focus: &mut Focus,
                                     latest: Option<Publication<'_>>,
                                     delta: i32,
                                     fresh: bool,
                                     events: Vec<Event>| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin(ui, None, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: screen,
                                span: Rangef::new(160.0, 790.0), y: 90.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = gate.draw_live_game(&mut rows, Step { item: prev, delta }, 42, latest, true, false);
                            rows.focus.end(&[], unused_fallback);
                        });
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                            w53_frame_texts(output, screen)
                        });
                        (intent, texts)
                    };

                    assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev1), 0, false, vec![]).0.is_none());
                    let rev1_intent = step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev1), 1, false, vec![]).0
                        .expect("initial Steam launch accepts unstamped first step");
                    assert_eq!(rev1_intent.authorize(pub_rev1), Some(("41", TrackChange::Volume(43))));
                    let started_key = step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev1),
                        1, false, key_edge(egui::Key::ArrowRight, false)).0
                        .expect("original Steam key-down succeeds before restart");
                    assert_eq!(started_key.authorize(pub_rev1), Some(("41", TrackChange::Volume(43))));

                    // Steam same-name restart (playing_revision 1 -> 2): Panel::sync_audio_scope +
                    // Panel::set_game_volume_view call retire_steam_launch() (possibly multiple times).
                    gate.retire_steam_launch();
                    gate.retire_steam_launch();
                    assert!(gate.fresh_direction_after_gap, "retire_steam_launch must latch fence after displayed track");
                    assert!(!rev1_intent.active());
                    drop(launch_guard.take());
                    launch_guard = Some(SyntheticLaunch::new(launch_rev2));

                    // T+1: Focus::end falls back to new restarted row id_rev2; consecutive=false blocks T+1.
                    assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), 1, false, vec![]).0.is_none());
                    assert_eq!(focus.current, Some(id_rev2));
                    // T+2..Tn: held repeats (delta=±1, neutral 0, repeat=true key) must NOT write to new process.
                    for delta in [1, -1, 0, 1] {
                        assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), delta, false, vec![]).0.is_none(),
                            "held repeat delta={delta} after Steam restart must be rejected ({lang:?}, {scale})");
                        assert_eq!(focus.current, Some(id_rev2));
                    }
                    assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), 1, false, key_edge(egui::Key::ArrowRight, true)).0.is_none(),
                        "keyboard auto-repeat after Steam restart must be rejected");
                    // Fresh direction edge writes to restarted process and clears fence.
                    let rev2_intent = step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), 1, true, vec![]).0
                        .expect("fresh stamped edge after Steam restart succeeds");
                    assert_eq!(rev2_intent.authorize(pub_rev2), Some(("41", TrackChange::Volume(49))));
                    assert!(rev2_intent.authorize(pub_rev1).is_none());
                    assert!(!gate.fresh_direction_after_gap);

                    // Steam -> Ambiguous -> Steam bounce: set_game_volume_view + draw_ambiguous_game call retire_steam_launch.
                    gate.retire_steam_launch();
                    // The left key is actually pressed while the ambiguous view
                    // is unavailable, before its held repeat reaches the game.
                    let mut raw_amb = egui::RawInput { screen_rect: Some(screen),
                        events: key_edge(egui::Key::ArrowLeft, false), ..Default::default() };
                    raw_amb.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                    let mut amb_out = ctx.run_ui(raw_amb, |ui| {
                        let prev = focus.current;
                        focus.begin(ui, None, false);
                        let mut rows = DrawerRows {
                            ui, theme: &theme, focus: &mut focus, clip: screen,
                            span: Rangef::new(160.0, 790.0), y: 90.0, s: scale,
                            active: true, place: Place::Page, open_style: true,
                        };
                        gate.draw_ambiguous_game(&mut rows, Step { item: prev, delta: 1 });
                        rows.focus.end(&[], unused_fallback);
                    });
                    let amb_texts = textures.with_frame(&mut amb_out, |frame, output| {
                        assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        w53_frame_texts(output, screen)
                    });
                    assert!(amb_texts.iter().any(|s| s == super::super::t!("No single running game is confirmed. Use the mixer.")));
                    // Returning from Ambiguous -> Steam calls retire_steam_launch() again in set_game_volume_view.
                    gate.retire_steam_launch();
                    assert!(gate.fresh_direction_after_gap && !rev2_intent.active());

                    // T+1 back on Steam: Focus::end returns focus to id_rev2; T+2..Tn held repeats rejected.
                    assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), 1, false, vec![]).0.is_none());
                    assert_eq!(focus.current, Some(id_rev2));
                    for delta in [1, -1, 0, 1] {
                        assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), delta, false, vec![]).0.is_none(),
                            "held repeat delta={delta} after Steam->Ambiguous->Steam must be rejected ({lang:?}, {scale})");
                    }
                    assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), -1, false, key_edge(egui::Key::ArrowLeft, true)).0.is_none());
                    let after_amb = step_game(&mut textures, &mut gate, &mut focus, Some(pub_rev2), -1, false, key_edge(egui::Key::ArrowLeft, false)).0
                        .expect("fresh repeat=false key edge after Ambiguous bounce succeeds");
                    assert_eq!(after_amb.authorize(pub_rev2), Some(("41", TrackChange::Volume(39))));
                    drop(launch_guard);

                    // --- Part 2: Shortcut same-name restart (serial 7 -> 8) ---
                    let live_7 = Arc::new(AtomicBool::new(true));
                    let live_8 = Arc::new(AtomicBool::new(true));
                    let lease_7 = w33_lease(7, &live_7);
                    let lease_8 = ShortcutAuthority {
                        identity: ShortcutIdentity { serial: 8, pid: 20, start_ticks: 733, ..lease_7.identity },
                        proof: ShortcutProof::Fixture(Arc::clone(&live_8)),
                    };
                    let sc_id_7 = select_shortcut(&lease_7, pub_sc_7).unwrap().row_id();
                    let sc_id_8 = select_shortcut(&lease_8, pub_sc_8).unwrap().row_id();
                    assert_ne!(sc_id_7, sc_id_8);

                    let mut sc_focus = Focus::default();
                    sc_focus.current = Some(sc_id_7);
                    let mut sc_gate = Gate::default();

                    let step_shortcut = |textures: &mut FrameTextures,
                                         gate: &mut Gate,
                                         focus: &mut Focus,
                                         lease: &ShortcutAuthority,
                                         latest: Option<Publication<'_>>,
                                         delta: i32,
                                         fresh: bool,
                                         events: Vec<Event>| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin(ui, None, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: screen,
                                span: Rangef::new(160.0, 790.0), y: 90.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = gate.draw_live_shortcut(&mut rows, Step { item: prev, delta }, Some(lease), latest, true, false);
                            rows.focus.end(&[], unused_fallback);
                        });
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };

                    assert!(step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, &lease_7, Some(pub_sc_7), 0, false, vec![]).is_none());
                    let sc7_intent = step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, &lease_7, Some(pub_sc_7), 1, false, vec![])
                        .expect("initial shortcut step succeeds");
                    assert_eq!(sc7_intent.authorize(pub_sc_7), Some(("41", TrackChange::Volume(43))));
                    let sc_key = step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, &lease_7,
                        Some(pub_sc_7), 1, false, key_edge(egui::Key::ArrowRight, false))
                        .expect("original shortcut key-down succeeds");
                    assert_eq!(sc_key.authorize(pub_sc_7), Some(("41", TrackChange::Volume(43))));

                    // Shortcut restarts (serial 7 -> 8): set_game_volume_view calls retire_steam_launch.
                    live_7.store(false, Ordering::Release);
                    sc_gate.retire_steam_launch();
                    assert!(sc_gate.fresh_direction_after_gap && !sc7_intent.active());

                    // T+1 falls back to sc_id_8; T+2..Tn held repeats must NOT write to new shortcut process.
                    assert!(step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, &lease_8, Some(pub_sc_8), 1, false, vec![]).is_none());
                    assert_eq!(sc_focus.current, Some(sc_id_8));
                    for delta in [1, -1, 0, 1] {
                        assert!(step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, &lease_8, Some(pub_sc_8), delta, false, vec![]).is_none(),
                            "held repeat delta={delta} after Shortcut serial 7->8 restart must be rejected ({lang:?}, {scale})");
                        assert_eq!(sc_focus.current, Some(sc_id_8));
                    }
                    assert!(step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, &lease_8, Some(pub_sc_8), 1, false, key_edge(egui::Key::ArrowRight, true)).is_none());
                    let sc8_intent = step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, &lease_8, Some(pub_sc_8), 1, true, vec![])
                        .expect("fresh edge after Shortcut restart succeeds");
                    assert_eq!(sc8_intent.authorize(pub_sc_8), Some(("41", TrackChange::Volume(57))));
                    assert!(sc8_intent.authorize(pub_sc_7).is_none());

                    // --- Part 3: Mixer::reset() after active rows fences held repeats until fresh edge ---
                    let mut mix_focus = Focus::default();
                    mix_focus.current = Some(mix_id_1);
                    let mut mixer = Mixer::default();
                    // Idle pre-display reset must not arm fresh_direction_all.
                    mixer.reset();
                    assert!(!mixer.fresh_direction_all);

                    let step_mixer = |textures: &mut FrameTextures,
                                      mixer: &mut Mixer,
                                      focus: &mut Focus,
                                      latest: Option<Publication<'_>>,
                                      delta: i32,
                                      fresh: bool,
                                      events: Vec<Event>| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: screen,
                                span: Rangef::new(160.0, 790.0), y: 20.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = mixer.draw(&mut rows, Step { item: prev, delta }, latest, true, false);
                            rows.focus.end(&[], unused_fallback);
                        });
                        textures.with_frame(&mut out, |frame, _| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        });
                        intent
                    };

                    assert!(step_mixer(&mut textures, &mut mixer, &mut mix_focus, Some(pub_rev1), 0, false, vec![]).is_none());
                    let mix1_intent = step_mixer(&mut textures, &mut mixer, &mut mix_focus, Some(pub_rev1), 1, false, vec![])
                        .expect("initial mixer step succeeds");
                    assert_eq!(mix1_intent.authorize(pub_rev1), Some(("41", TrackChange::Volume(43))));
                    let mix_key = step_mixer(&mut textures, &mut mixer, &mut mix_focus, Some(pub_rev1),
                        1, false, key_edge(egui::Key::ArrowRight, false)).expect("original mixer key-down succeeds");
                    assert_eq!(mix_key.authorize(pub_rev1), Some(("41", TrackChange::Volume(43))));

                    // Repeated Mixer::reset() (e.g. scope rev1 -> None -> rev2) latches and preserves fence.
                    mixer.reset();
                    mixer.reset();
                    assert!(mixer.fresh_direction_all && !mix1_intent.active());

                    // T+1 falls back to mix_id_2; T+2..Tn held repeats rejected; fresh edge writes.
                    assert!(step_mixer(&mut textures, &mut mixer, &mut mix_focus, Some(pub_rev2), 1, false, vec![]).is_none());
                    assert_eq!(mix_focus.current, Some(mix_id_2));
                    for delta in [1, -1, 0, 1] {
                        assert!(step_mixer(&mut textures, &mut mixer, &mut mix_focus, Some(pub_rev2), delta, false, vec![]).is_none(),
                            "held repeat delta={delta} after Mixer::reset must be rejected ({lang:?}, {scale})");
                        assert_eq!(mix_focus.current, Some(mix_id_2));
                    }
                    assert!(step_mixer(&mut textures, &mut mixer, &mut mix_focus, Some(pub_rev2), 1, false, key_edge(egui::Key::ArrowRight, true)).is_none());
                    let mix2_intent = step_mixer(&mut textures, &mut mixer, &mut mix_focus, Some(pub_rev2), 1, true, vec![])
                        .expect("fresh edge after Mixer::reset succeeds");
                    assert_eq!(mix2_intent.authorize(pub_rev2), Some(("41", TrackChange::Volume(49))));
                    assert!(!mixer.fresh_direction_all);
                }
            });
        }
    }

    #[test]
    fn w53_m31u_single_track_replacement_drops_stale_hold_and_fences_repeats() {
        let _witness = SyntheticLaunch::new(w52_observed_launch());
        let t41 = w33_observed(&w37_secure_game_track(41, 74, 19, 38));
        let t42 = w33_observed(&w37_secure_game_track(42, 75, 19, 60));
        let pub_41 = w37_live_game(&t41);
        let pub_42 = w37_live_game(&t42);
        let id_41 = select(Some(42), pub_41).unwrap().row_id();
        let id_42 = select(Some(42), pub_42).unwrap().row_id();
        assert_ne!(id_41, id_42);

        let live = Arc::new(AtomicBool::new(true));
        let lease = w33_lease(7, &live);
        let sc41 = w33_observed(&w33_track(41, Some(74), 19, Some(19), 38));
        let sc42 = w33_observed(&w33_track(42, Some(75), 19, Some(19), 50));
        let pub_sc41 = w33_publication(&sc41);
        let pub_sc42 = w33_publication(&sc42);
        let sc_id_41 = select_shortcut(&lease, pub_sc41).unwrap().row_id();
        let sc_id_42 = select_shortcut(&lease, pub_sc42).unwrap().row_id();
        assert_ne!(sc_id_41, sc_id_42);

        let sibling_id = Id::new("w53-m31u-sibling-row");
        let key_edge = |repeat| fixture_direction_key_edge(egui::Key::ArrowRight, repeat);

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.5_f32] {
                    let ctx = w53_steam_ctx();
                    let mut textures = FrameTextures::default();
                    let theme = Theme::default();
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 960.0));

                    // --- Part 1: Steam single-track #41 -> #42 replacement vs true disconnect ---
                    let mut focus = Focus::default();
                    focus.current = Some(id_41);
                    let mut gate = Gate::default();

                    let step_game = |textures: &mut FrameTextures,
                                     gate: &mut Gate,
                                     focus: &mut Focus,
                                     latest: Option<Publication<'_>>,
                                     delta: i32,
                                     fresh: bool,
                                     events: Vec<Event>,
                                     fallback: &[Id]| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut has_41 = false;
                        let mut has_42 = false;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin(ui, None, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: screen,
                                span: Rangef::new(160.0, 790.0), y: 90.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = gate.draw_live_game(&mut rows, Step { item: prev, delta }, 42, latest, true, false);
                            has_41 = rows.focus.exists(id_41);
                            has_42 = rows.focus.exists(id_42);
                            let sib_rect = rows.next_rect(48.0);
                            let _ = rows.focus.item(rows.ui, sibling_id, sib_rect, screen, Place::Page);
                            rows.focus.end(fallback, sibling_id);
                        });
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                            w53_frame_texts(output, screen)
                        });
                        (intent, texts, has_41, has_42)
                    };

                    assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_41), 0, false, vec![], &[id_41]).0.is_none());
                    let old = step_game(&mut textures, &mut gate, &mut focus, Some(pub_41), 1, false, vec![], &[id_41]).0
                        .expect("initial track #41 writes");
                    assert_eq!(old.authorize(pub_41), Some(("41", TrackChange::Volume(43))));
                    assert_eq!(gate.focus_hold.0.as_ref().map(|h| h.id), Some(id_41));
                    let started_key = step_game(&mut textures, &mut gate, &mut focus, Some(pub_41),
                        1, false, key_edge(false), &[id_41]).0.expect("original #41 key-down succeeds");
                    assert_eq!(started_key.authorize(pub_41), Some(("41", TrackChange::Volume(43))));

                    // Track switches #41 -> #42 (same game, same PID): healthy #42 renders without
                    // stale Unavailable anchor below it, focus falls onto #42, and fence arms.
                    let (sw, sw_texts, has_41, has_42) =
                        step_game(&mut textures, &mut gate, &mut focus, Some(pub_42), 1, false, vec![], &[id_42]);
                    assert!(sw.is_none() && !old.active());
                    assert!(!has_41 && has_42, "dead #41 anchor must not coexist with healthy replacement #42");
                    assert!(!sw_texts.iter().any(|s| s == super::super::t!("Unavailable")),
                        "healthy single-track replacement #42 must not render bogus Unavailable note ({lang:?}, {scale})");
                    assert!(gate.focus_hold.0.is_none());
                    assert!(gate.fresh_direction_after_gap);
                    assert_eq!(focus.current, Some(id_42), "focus must move to healthy #42 instead of locking on dead #41");

                    // Held repeats on #42 must be rejected until a fresh direction edge arrives.
                    for delta in [1, -1, 0, 1] {
                        let (intent, texts, _, _) =
                            step_game(&mut textures, &mut gate, &mut focus, Some(pub_42), delta, false, vec![], &[id_42]);
                        assert!(intent.is_none(), "held repeat delta={delta} on replacement #42 must be rejected");
                        assert!(!texts.iter().any(|s| s == super::super::t!("Unavailable")));
                        assert_eq!(focus.current, Some(id_42));
                    }
                    assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_42), 1, false, key_edge(true), &[id_42]).0.is_none());
                    let new_42 = step_game(&mut textures, &mut gate, &mut focus, Some(pub_42), 1, true, vec![], &[id_42]).0
                        .expect("fresh edge on replacement #42 succeeds");
                    assert_eq!(new_42.authorize(pub_42), Some(("42", TrackChange::Volume(65))));
                    assert_eq!(gate.focus_hold.0.as_ref().map(|h| h.id), Some(id_42));

                    // True disconnect (self.displayed == None) STILL preserves the 8-second hotplug focus anchor.
                    let (gap, gap_texts, _, gap_has_42) =
                        step_game(&mut textures, &mut gate, &mut focus, None, 1, false, vec![], &[sibling_id]);
                    assert!(gap.is_none() && gate.displayed.is_none() && gap_has_42);
                    assert_eq!(focus.current, Some(id_42), "true disconnect must retain TrackFocusHold anchor");
                    assert!(gap_texts.iter().any(|s| s == super::super::t!("Unavailable")));
                    assert!(gate.focus_hold.0.is_some() && gate.fresh_direction_after_gap);

                    // Returning after true disconnect fences held repeats across T+1 and T+2, then accepts a fresh edge.
                    for delta in [1, 1, 0, -1] {
                        assert!(step_game(&mut textures, &mut gate, &mut focus, Some(pub_42), delta, false, vec![], &[sibling_id]).0.is_none());
                        assert_eq!(focus.current, Some(id_42));
                    }
                    let rec = step_game(&mut textures, &mut gate, &mut focus, Some(pub_42), 1, false, key_edge(false), &[sibling_id]).0
                        .expect("fresh key edge after true disconnect succeeds");
                    assert_eq!(rec.authorize(pub_42), Some(("42", TrackChange::Volume(65))));

                    // --- Part 2: Shortcut single-track #41 -> #42 replacement vs true disconnect ---
                    let mut sc_focus = Focus::default();
                    sc_focus.current = Some(sc_id_41);
                    let mut sc_gate = Gate::default();

                    let step_shortcut = |textures: &mut FrameTextures,
                                         gate: &mut Gate,
                                         focus: &mut Focus,
                                         latest: Option<Publication<'_>>,
                                         delta: i32,
                                         fresh: bool,
                                         events: Vec<Event>,
                                         fallback: &[Id]| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut intent = None;
                        let mut has_41 = false;
                        let mut has_42 = false;
                        let mut out = ctx.run_ui(raw, |ui| {
                            if fresh {
                                stamp_gain_direction(ui.ctx(), delta.signum());
                            }
                            let prev = focus.current;
                            focus.begin(ui, None, false);
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus, clip: screen,
                                span: Rangef::new(160.0, 790.0), y: 90.0, s: scale,
                                active: true, place: Place::Page, open_style: true,
                            };
                            intent = gate.draw_live_shortcut(&mut rows, Step { item: prev, delta }, Some(&lease), latest, true, false);
                            has_41 = rows.focus.exists(sc_id_41);
                            has_42 = rows.focus.exists(sc_id_42);
                            let sib_rect = rows.next_rect(48.0);
                            let _ = rows.focus.item(rows.ui, sibling_id, sib_rect, screen, Place::Page);
                            rows.focus.end(fallback, sibling_id);
                        });
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                            w53_frame_texts(output, screen)
                        });
                        (intent, texts, has_41, has_42)
                    };

                    assert!(step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, Some(pub_sc41), 0, false, vec![], &[sc_id_41]).0.is_none());
                    let sc_old = step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, Some(pub_sc41), 1, false, vec![], &[sc_id_41]).0
                        .expect("initial shortcut track #41 writes");
                    assert_eq!(sc_old.authorize(pub_sc41), Some(("41", TrackChange::Volume(43))));
                    assert_eq!(sc_gate.focus_hold.0.as_ref().map(|h| h.id), Some(sc_id_41));

                    let (sc_sw, sc_texts, sc_has_41, sc_has_42) =
                        step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, Some(pub_sc42), 1, false, vec![], &[sc_id_42]);
                    assert!(sc_sw.is_none() && !sc_old.active());
                    assert!(!sc_has_41 && sc_has_42);
                    assert!(!sc_texts.iter().any(|s| s == super::super::t!("Unavailable")),
                        "shortcut single-track replacement #42 must not render bogus Unavailable note ({lang:?}, {scale})");
                    assert!(sc_gate.focus_hold.0.is_none() && sc_gate.fresh_direction_after_gap);
                    assert_eq!(sc_focus.current, Some(sc_id_42));

                    for delta in [1, -1, 0, 1] {
                        assert!(step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, Some(pub_sc42), delta, false, vec![], &[sc_id_42]).0.is_none());
                        assert_eq!(sc_focus.current, Some(sc_id_42));
                    }
                    let sc_new = step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, Some(pub_sc42), 1, true, vec![], &[sc_id_42]).0
                        .expect("fresh edge on shortcut replacement #42 succeeds");
                    assert_eq!(sc_new.authorize(pub_sc42), Some(("42", TrackChange::Volume(55))));

                    // True disconnect on shortcut still retains TrackFocusHold anchor.
                    let (sc_gap, sc_gap_texts, _, sc_gap_has_42) =
                        step_shortcut(&mut textures, &mut sc_gate, &mut sc_focus, None, 1, false, vec![], &[sibling_id]);
                    assert!(sc_gap.is_none() && sc_gate.displayed.is_none() && sc_gap_has_42);
                    assert_eq!(sc_focus.current, Some(sc_id_42));
                    assert!(sc_gap_texts.iter().any(|s| s == super::super::t!("Unavailable")));
                }
            });
        }
    }
    #[test]
    fn m57l_mixer_live_drag_lease_rejects_same_name_rebuilds() {
        // Same name and numeric ID, even when the endpoint-only change
        // keeps the exact same navigational ID. Gain writes need more.
        let initial = [m42m_twin("41", 9, 500, 38), m42m_twin("42", 11, 601, 62)];
        let mut endpoint = initial.clone();
        endpoint[0].pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap().sink_serial = 501;
        let mut rebuilt = initial.clone();
        rebuilt[0].secure_pid = Some(20);
        let r = rebuilt[0].pulse_receipt.as_mut().unwrap();
        r.process_pid = Some(20);
        r.secure_pid = Some(20);
        r.serial += 1000;
        r.track_owner.as_mut().unwrap().process_start = 733;
        let mut new_scope = w15_owner();
        new_scope.playing_revision += 1;
        new_scope.playing = Some(43);
        let mut switched_game = rebuilt.clone();
        switched_game[0].app_id = Some(43);
        switched_game[0].pulse_receipt.as_mut().unwrap().game = Some(43);
        let start = w37_live_game(&initial);
        for changed in [w37_live_game(&endpoint), w37_live_game(&rebuilt),
            Publication { owner: Some(new_scope), ..w37_live_game(&switched_game) }] {
            let original = select_stream(None, start, &initial[0]).unwrap();
            let successor = select_stream(None, changed, &changed.streams[0]).unwrap();
            assert_eq!(original.app_name, successor.app_name);
            assert_eq!(original.numeric_id, successor.numeric_id);
            assert_ne!(original, successor);
            if changed.streams[0].secure_pid == initial[0].secure_pid {
                assert_eq!(original.row_id(), successor.row_id());
            }
            for scale in [1.42_f32, 1.5_f32] {
                let ctx = w53_steam_ctx();
                let mut textures = FrameTextures::default();
                let theme = Theme::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 960.0));
                let pane = Rect::from_min_size(egui::pos2(360.0, 40.0), vec2(520.0, 760.0));
                let mut focus = Focus::default();
                let mut mixer = Mixer::default();
                let mut time = 1.0_f64;
                let mut run = |mixer: &mut Mixer, latest: Publication<'_>, events: Vec<Event>| {
                    time += 0.05;
                    let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                    let mut intent = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                        child.set_clip_rect(pane);
                        let prev = focus.current;
                        focus.begin(&child, None, false);
                        let mut rows = DrawerRows { ui: &child, theme: &theme, focus: &mut focus,
                            clip: pane, span: Rangef::new(pane.left()+24.0, pane.right()-24.0),
                            y: pane.top()+48.0, s: scale, active: true, place: Place::Page, open_style: true };
                        intent = mixer.draw(&mut rows, Step { item: prev, delta: 0 }, Some(latest), true, false);
                    });
                    textures.with_frame(&mut out, |frame, _| {
                        assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                    });
                    intent
                };
                let mouse = |pos, pressed| vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }];
                assert!(run(&mut mixer, start, vec![]).is_none());
                let rect = mixer.rows[&41].gain_rect.expect("real mixer gain row");
                let at = |fraction| Pos2::new(rect.left() + rect.width()*fraction, rect.center().y);
                let old = run(&mut mixer, start, mouse(at(0.55), true)).expect("fresh original down");
                assert!(matches!(old.authorize(start), Some(("41", TrackChange::Volume(_)))));
                let moving = run(&mut mixer, start, vec![Event::PointerMoved(at(0.68))]).expect("valid continuous drag");
                assert!(matches!(moving.authorize(start), Some(("41", TrackChange::Volume(_)))));
                assert!(mixer.rows[&41].pointer_owner);
                // Before the next UI frame, even a still-live old intent
                // must fail authorization against the changed publication.
                assert!(old.authorize(changed).is_none() && moving.authorize(changed).is_none());
                assert!(run(&mut mixer, changed, vec![Event::PointerMoved(at(0.79))]).is_none());
                assert!(!mixer.rows[&41].pointer_owner && !old.active() && !moving.active());
                assert!(run(&mut mixer, changed, vec![Event::PointerMoved(at(0.84))]).is_none());
                assert!(run(&mut mixer, changed, mouse(at(0.84), false)).is_none());
                assert!(run(&mut mixer, changed, vec![]).is_none());
                let fresh = run(&mut mixer, changed, mouse(at(0.55), true)).expect("fresh new contact on successor");
                assert!(matches!(fresh.authorize(changed), Some(("41", TrackChange::Volume(_)))));
                assert!(fresh.authorize(start).is_none());
                let moved = run(&mut mixer, changed, vec![Event::PointerMoved(at(0.71))]).expect("valid successor drag");
                assert!(matches!(moved.authorize(changed), Some(("41", TrackChange::Volume(_)))));
                assert!(run(&mut mixer, changed, mouse(at(0.71), false)).is_none());
                assert_eq!(changed.streams[1].observed_pulse_volume(), Some(62));
            }
        }
    }

}

#[cfg(test)]
mod m60r_real_slice {
use super::*;
use crate::bigpicture::focus::{Focus, Place};
use super::super::{is_steam_skin, level_with_contact_rect};
use egui::{Rangef, Rect, pos2, vec2};
use ui::{Theme, icons};
fn track_level(rows: &mut DrawerRows<'_>, step: Step, key: &str, value: u8, writable: bool) -> Option<u8> {
    let gain_control = control_rect(rows, if is_steam_skin(rows.ui.ctx()) { 64.0 } else { 80.0 });
    level_with_contact_rect(rows, step, key, icons::SPEAKER_HIGH, "Synthetic tail", Some(value), 0, writable, Some(gain_control))
}
use egui::{Event, PointerButton, Modifiers};
use crate::test_textures::FrameTextures;
#[test]
fn mixer_19th_track_inner_clip_retains_layout_and_admits_fresh_step() {
    for s in [1.0_f32,1.25,1.42,1.5] {
        let ctx=egui::Context::default(); let mut tex=FrameTextures::default();
        let mut focus=Focus::default(); let theme=Theme::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let clip=Rect::from_min_size(pos2(25.,40.),vec2(500.*s,120.*s));
        let screen=Rect::from_min_size(pos2(0.,0.),vec2(1000.,800.));
        let tail=qa_id("app-volume-59");
        let mut frame=|offset:f32,delta:i32,clip_now:Rect,events:Vec<Event>,active:bool,popup:bool|{
            let mut result=(None,false,0.0);
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                if popup{egui::Popup::open_id(&ctx,Id::new("popup"))}else{egui::Popup::close_all(&ctx)}
                ui.set_clip_rect(clip_now);
                focus.current=Some(tail);
                focus.begin(ui,None,false);
                let mut rows=DrawerRows{ui,theme:&theme,focus:&mut focus,clip:clip_now,span:Rangef::new(clip.left()+20.,clip.right()-20.),y:clip.top()-offset,s,active,place:Place::Page,open_style:true};
                for n in 41..=59 {
                    let key=format!("app-volume-{n}");
                    let geometry=control_geometry(&rows,64.0);
                    let live=geometry.is_some();
                    if !live && active {let rect=control_rect(&rows,64.0);let _=rows.focus.item(rows.ui,qa_id(&key),rect,Rect::NOTHING,rows.place);}
                    let proposed=track_level(&mut rows,Step{item:Some(tail),delta},&key,38,live);
                    if n==59 {result=(proposed,live,rows.y-(clip.top()-offset));}
                    else {assert!(proposed.is_none());}
                }
            });
            tex.finish(&mut out);result
        };
        let far=frame(0.,1,clip,vec![],true,false);
        assert_eq!(far.0,None);assert!(!far.1);
        let off=18.*64.*s;
        let seen=frame(off,0,clip,vec![],true,false);assert!(seen.1);
        assert!((seen.2-far.2).abs()<0.01);
        let step=frame(off,1,clip,vec![],true,false);
        assert_eq!(step.0,Some(43),"fresh on exact wholly visible tail, scale {s}");
        let short=Rect::from_min_max(clip.min,pos2(clip.right(),clip.top()+63.*s));
        assert_eq!(frame(off,1,short,vec![],true,false).0,None);
        assert_eq!(frame(off,1,clip,vec![],true,true).0,None);
        assert_eq!(frame(off,1,clip,vec![],false,false).0,None);
    }
}
#[test]
fn mixer_single_tail_tracks_inner_not_bleed_at_150_percent() {
    let ctx=egui::Context::default();let mut tex=FrameTextures::default();
    ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());ui::install_fonts(&ctx);
    let theme=Theme::default();let mut focus=Focus::default();let s=1.5;
    let pane=Rect::from_min_size(pos2(300.,20.),vec2(430.,660.));
    let screen=Rect::from_min_size(pos2(0.,0.),vec2(960.,720.));
    let key="app-volume-42";let gain=qa_id(key);
    let mut frame=|selected:Id,delta:i32,active:bool,cover:bool,events:Vec<Event>,pane_clip:Rect,enabled:bool|{
        let mut result=(None,false);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
            if cover{egui::Popup::open_id(&ctx,Id::new("cover"))}else{egui::Popup::close_all(&ctx)}
            let mut body=ui.new_child(egui::UiBuilder::new().max_rect(pane));
            body.set_clip_rect(pane_clip);if !enabled {body.disable();}
            focus.current=Some(selected);focus.begin(&body,None,false);
            let mut rows=DrawerRows{ui:&body,focus:&mut focus,theme:&theme,clip:pane_clip,span:Rangef::new(pane.left()+16.,pane.right()-16.),y:pane.top()+10.,s,active,place:Place::Page,open_style:true};
            let geometry=control_geometry(&rows,64.);
            if delta!=0 {stamp_gain_direction(&ctx,delta);}
            let step=Step{item:Some(gain),delta};
            let proposed=track_level(&mut rows,step,key,26,true);
            result=(proposed,geometry.is_some());
        });
        tex.finish(&mut out); result
    };
    assert_eq!(frame(gain,0,true,false,vec![],pane,true).0,None);
    assert_eq!(frame(gain,1,true,false,vec![],pane,true),(Some(31),true));
    let bleed=pos2(pane.left()+6.,pane.top()+35.);let inside=pos2(pane.center().x,pane.top()+45.);
    let edge=|pos,pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
    assert_eq!(frame(gain,0,true,false,vec![Event::PointerMoved(bleed),edge(bleed,true)],pane,true).0,None);
    assert_eq!(frame(gain,0,true,false,vec![edge(bleed,false)],pane,true).0,None);
    frame(gain,0,true,false,vec![],pane,true);
    assert!(frame(gain,0,true,false,vec![Event::PointerMoved(inside),edge(inside,true)],pane,true).0.is_some());
    assert_eq!(frame(gain,0,true,true,vec![Event::PointerMoved(inside+vec2(70.,0.))],pane,true).0,None);
    assert_eq!(frame(gain,0,true,false,vec![Event::PointerMoved(inside+vec2(90.,0.))],pane,true).0,None);
    assert_eq!(frame(gain,1,true,false,vec![edge(inside,false)],pane,true).0,None);
    assert_eq!(frame(gain,1,true,false,vec![],pane,true),(Some(31),true));
    assert_eq!(frame(Id::new("wrong"),1,true,false,vec![],pane,true).0,None);
    let short=Rect::from_min_max(pane.min,pos2(pane.right(),pane.top()+105.));
    assert_eq!(frame(gain,1,true,false,vec![],short,true),(None,false));
    assert_eq!(frame(gain,1,true,false,vec![],pane,false),(None,false));
}
}
