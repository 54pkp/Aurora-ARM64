//! Odin system controls. Only the worker is allowed to touch an audio or
//! backlight backend. Cached requests are explicitly marked as unconfirmed.
use super::super::quick_access::app_volume_target::{
    AudioScope, Intent, MixerProbeTarget, Publication, PulsePriority, StreamBackend, TrackChange,
};
use super::super::quick_access::{QamOutputKey, QamOutputOutcome};
use super::audio_mixer::{
    self, AppAudioStream, AudioDeviceKind, AudioOutputDevice, AudioPrefsCache, AudioUiPrefs,
    BluetoothAudioCardInfo, HeadphoneUnplugGuard, PulseStreamReceipt,
};
use super::display_ergonomics::{AmbientIssue, AmbientLightView, BacklightCurve, ODIN3_MAX_BRIGHTNESS, ambient_light};
use super::net_diag::{
    EthernetReadback, SavedWifiNetwork, ScopedWifiReadback, WifiConnectionDetail, WifiNetwork, WifiNetworkDetails,
    WifiSecurity, is_valid_nmcli_uuid, validate_wifi_ssid,
};
pub use super::radio_error::RadioError;
use super::{RUNTIME_TOUCHSCREEN, SystemStatus, clock, host_hardware_info};
use super::telemetry::{Battery, BluetoothPower, Health, Refresh, Wifi};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, atomic::{AtomicU64, Ordering}};
use std::time::{Duration, Instant};

/// Per-family evidence from the existing passive route observation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum DefaultRoute<T> {
    #[default]
    Unknown,
    VerifiedAbsent,
    Present(T),
}

impl<T> DefaultRoute<T> {
    fn interface(&self) -> Option<&T> {
        if let Self::Present(value) = self { Some(value) } else { None }
    }

    fn map<U>(self, f: impl FnOnce(T) -> U) -> DefaultRoute<U> {
        match self {
            Self::Unknown => DefaultRoute::Unknown,
            Self::VerifiedAbsent => DefaultRoute::VerifiedAbsent,
            Self::Present(value) => DefaultRoute::Present(f(value)),
        }
    }
}

impl<T> From<Option<T>> for DefaultRoute<T> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Unknown, Self::Present)
    }
}

// The Odin repaint policy needs a borrowed route, not an allocated page copy.
impl super::super::BigPicture {
    pub(crate) fn passive_client_route(&self) -> bool {
        use super::super::{Page, Tab};
        self.active && match self.stack.last() {
            None => self.tab != Tab::Friends,
            Some(Page::Tab(Tab::Friends) | Page::Friend(_) | Page::Chat(_) | Page::Group(_)
                | Page::Profile(_) | Page::ProfileGames(_) | Page::ProfileBadges(_)
                | Page::ProfileCards(..) | Page::ProfileReviews(_) | Page::ProfileGroups(_)
                | Page::ProfileEdit) => false,
            Some(_) => true,
        }
    }
}

const MIXER_SAMPLE_VALID: Duration = Duration::from_secs(6);
const SETTINGS_MIXER_RECHECK: Duration = Duration::from_secs(2);
const MIXER_WRITE_WINDOW: Duration = Duration::from_secs(2);
const MIXER_PROBE_BUDGET: Duration = Duration::from_millis(900);

const RADIO_JOB_DEADLINE: Duration = Duration::from_secs(5);
const WIFI_JOB_DEADLINE: Duration = Duration::from_secs(20);
const WIFI_DETAIL_RECHECK: Duration = Duration::from_secs(4);
const WIFI_DETAIL_VALID: Duration = Duration::from_secs(7);
const ETHERNET_RECHECK: Duration = Duration::from_secs(5);
const ETHERNET_VALID: Duration = Duration::from_secs(7);
const ETHERNET_PROBE_BUDGET: Duration = Duration::from_millis(1200);
const RADIO_FRESH_WINDOW: Duration = Duration::from_secs(4);
static NEXT_QAM_RADIO_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_BT_QUICK_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_WIFI_JOIN_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_WIFI_DISCONNECT_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_WIFI_DETAILS_ASSOCIATION: AtomicU64 = AtomicU64::new(1);
const WIFI_JOIN_RESULT_VALID: Duration = Duration::from_secs(25);
const NETWORK_OBSERVATION_VALID: Duration = Duration::from_secs(15);
const WIFI_LINK_VALID: Duration = Duration::from_secs(4);
const WIFI_LINK_RECHECK: Duration = Duration::from_secs(2);
const WIFI_LINK_BUDGET: Duration = Duration::from_millis(1200);
const LIVE_HEALTH_RECHECK: Duration = Duration::from_secs(10);
const LIVE_HEALTH_RETRY: Duration = Duration::from_secs(3);
const LIVE_HEALTH_BUDGET: Duration = Duration::from_millis(1500);
const NETWORK_RECHECK_DELAY: Duration = Duration::from_secs(3);
const BT_SETTLE_TIMEOUT: Duration = Duration::from_millis(2500);
const BT_SETTLE_POLL_INTERVAL: Duration = Duration::from_millis(200);
const BT_SETTLE_MAX_POLLS: u8 = 12;
const BT_POWER_ON_MAX_RETRIES: u8 = 2;

mod host;
mod adaptive;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    Pulse { name: String, index: u32 },
    // A speaker and jack may share the same sink name and index.
    PulsePort { name: String, index: u32, port: String },
    Wire { id: u32, serial: u64, name: String },
}

// The native source ID is a presentation of this exact inspected Wire
// endpoint, not an alias, guessed graph index or independent receipt.
fn mic_wire_source_matches(target: &Target, source: &str) -> bool {
    let Target::Wire { id, serial, name } = target else { return false };
    if *id == 0 || *id == u32::MAX || *serial == 0 || name.is_empty() || name.ends_with(".monitor") {
        return false;
    }
    let Some(rest) = source.strip_prefix("wire:") else { return false; };
    let Some((actual_id, rest)) = rest.split_once(':') else { return false; };
    let Some((actual_serial, actual_name)) = rest.split_once(':') else { return false; };
    // Positive canonical decimal, no leading zero or alternate numeric role.
    let canonical = |value: &str| !value.is_empty() && !value.starts_with('0')
        && value.bytes().all(|b| b.is_ascii_digit());
    canonical(actual_id) && canonical(actual_serial)
        && actual_id.parse::<u32>() == Ok(*id) && actual_serial.parse::<u64>() == Ok(*serial)
        && actual_name == name.as_str()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Output {
    pub target: Target,
    pub label: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Audio {
    current: Output,
    outputs: Vec<Output>,
    volume: u16,
    muted: bool,
}

// Master level/mute, display labels, inventory order and unchanged route
// observations are not per-app graph cutovers. Missing/replaced targets are.
fn same_track_output_inventory(old: Option<&Audio>, new: Option<&Audio>) -> bool {
    match (old, new) {
        (None, None) => true,
        (Some(a), Some(b)) => a.current.target == b.current.target
            && a.outputs.len() == b.outputs.len()
            && a.outputs.iter().all(|row| {
                let count = |audio: &Audio| audio.outputs.iter().filter(|o| o.target == row.target).count();
                count(a) == count(b)
            }),
        _ => false,
    }
}

/// Settings-only authority from the actual managed, pinned local Pulse
/// observation. The ordinary QAM target/level readback is not this witness.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SettingsOutputWitness {
    target: audio_mixer::SettingsAudioTarget,
    port: Option<String>,
    managed: Target,
    host_epoch: u64,
    observed_at: Instant,
}

#[derive(Clone,Debug)]
struct SettingsOutputLease(Arc<std::sync::atomic::AtomicBool>);

impl SettingsOutputLease {
    fn new()->Self {Self(Arc::new(std::sync::atomic::AtomicBool::new(true)))}
    fn live(&self)->bool {self.0.load(Ordering::Acquire)}
    fn retire(&self){self.0.store(false,Ordering::Release);}
}
impl PartialEq for SettingsOutputLease {
    fn eq(&self,other:&Self)->bool{Arc::ptr_eq(&self.0,&other.0)}
}

impl SettingsOutputWitness {
    fn mono_physical(&self, current: &Target, lease: &SettingsOutputLease, now: Instant)
        -> Option<audio_mixer::mono::PhysicalOutput>
    {
        if current != &self.managed || mono_inlet_target(current) { return None; }
        let exact = match (current, self.port.as_ref()) {
            (Target::Pulse { name, index }, None) =>
                name == &self.target.name && *index == self.target.index,
            (Target::PulsePort { name, index, port }, Some(proved)) =>
                name == &self.target.name && *index == self.target.index && proved == port,
            _ => false,
        };
        if !exact { return None; }
        let output = audio_mixer::mono::PhysicalOutput {
            target: self.target.clone(), port: self.port.clone(), epoch: self.host_epoch,
            sampled_at: self.observed_at, lease: lease.0.clone(),
        };
        output.current(now).then_some(output)
    }
}

type MonoVisit = (u64, u64);
type MonoRead = (MonoVisit, Instant);
const MONO_READ_BUDGET: Duration = Duration::from_secs(3);

/// Accessibility owns only observations, never a volume/route action, mixer
/// invocation, or unplug receipt. Only a visible row can enqueue another read.
#[derive(Default)]
struct MonoDemand {
    visit: Option<MonoVisit>,
    last_attempt: Option<Instant>,
    completed: Option<Instant>,
    sample: Option<audio_mixer::mono::PhysicalOutput>,
}
impl MonoDemand {
    fn retire(&mut self) {
        if let Some(old) = self.sample.take() { old.lease.store(false, Ordering::Release); }
        self.completed = None;
    }

    fn enter(&mut self, visit: MonoVisit) {
        if self.visit != Some(visit) {
            self.retire();
            self.visit = Some(visit);
            // Keep the attempt throttle across quick leave/reopen cycles.
        }
    }

    fn schedule(&mut self, visit: MonoVisit, now: Instant, valid: bool, busy: bool) -> (Option<MonoRead>, Duration) {
        self.enter(visit);
        let cadence = Duration::from_secs(if valid { 4 } else { 2 });
        // The worker repaints on completion. A stuck read cannot create a
        // second read, and an unchanged/failed read has a bounded retry.
        if busy { return (None, cadence); }
        if let Some(wait) = self.last_attempt.and_then(|at| at.checked_add(cadence))
            .and_then(|due| due.checked_duration_since(now)).filter(|d| !d.is_zero())
        { return (None, wait); }
        self.last_attempt = Some(now);
        (Some((visit, now)), cadence)
    }

    fn finish(&mut self, (visit, queued): MonoRead, read: Option<(Target, SettingsOutputWitness)>, now: Instant) {
        if self.visit != Some(visit) || self.last_attempt != Some(queued) { return; }
        let next = read.and_then(|(managed, proof)| {
            if proof.observed_at < queued || now.checked_duration_since(queued)? >= MONO_READ_BUDGET { return None; }
            let lease = SettingsOutputLease(self.sample.as_ref().filter(|p| p.lease.load(Ordering::Acquire)).map(|p| p.lease.clone())
                .unwrap_or_else(|| SettingsOutputLease::new().0));
            let mut fresh = proof.mono_physical(&managed, &lease, now)?;
            if self.sample.as_ref().is_some_and(|old| !old.same_route(&fresh)) {
                fresh.lease = SettingsOutputLease::new().0;
            }
            Some(fresh)
        });
        if self.sample.as_ref().is_some_and(|old| next.as_ref().is_none_or(|n| !old.same_route(n))) {
            self.retire();
        }
        self.sample = next;
        self.completed = Some(now);
        if self.sample.is_none() { self.last_attempt = Some(now); }
    }

    fn output(&self, visit: MonoVisit, published: &Controls, now: Instant) -> Option<audio_mixer::mono::PhysicalOutput> {
        if self.visit != Some(visit) || published.unavailable || published.loading
            || published.switching || published.pending_audio || published.audio_error { return None; }
        // A later failed private observation must not reveal an older successful
        // Settings observation again. Conversely a genuinely newer managed sample wins.
        published.mono_output_witness(now)
            .filter(|o| self.completed.is_none_or(|at| o.sampled_at > at))
            .or_else(|| self.sample.as_ref().filter(|o| o.current(now)).cloned())
    }
}

#[cfg(test)]
fn m43f_mono_fixture(when: Instant, serial: u64, name: &str, port: &str) -> (Target, SettingsOutputWitness) {
    use audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
    let managed = Target::PulsePort { name: name.into(), index: 5, port: port.into() };
    let target = SettingsAudioTarget { server: SettingsAudioServer { cookie:11, socket_device:22, socket_inode:33 },
        kind: SettingsAudioKind::Output, index:5, serial, name:name.into() };
    (managed.clone(), SettingsOutputWitness { managed, target, port:Some(port.into()),
        host_epoch:Controls::settings_output_epoch(), observed_at:when })
}

#[test]
fn w53_m43f_mono_cold_accessibility_stable_renewal_then_same_label_switch() {
    let t = Instant::now();
    let v = (51, 42);
    let c = Controls::default();
    let mut d = MonoDemand::default();
    assert!(c.mono_output_witness(t).is_none(), "Home has no Audio/QAM sample");
    let (first, _) = d.schedule(v, t, false, false);
    let t1 = t + Duration::from_millis(10);
    assert!(d.schedule(v, t1, false, true).0.is_none(), "single in-flight read");
    assert!(d.output(v, &c, t1).is_none());
    d.finish(first.unwrap(), Some(m43f_mono_fixture(t1, 10, "same", "speaker")), t1);
    let speaker = d.output(v, &c, t1).unwrap();
    assert!(c.mono_output_witness(t1).is_none(), "private witness is not published to shared controls");
    assert!(d.schedule(v, t + Duration::from_millis(3999), true, false).0.is_none());
    let t2 = t + Duration::from_secs(4);
    let second = d.schedule(v, t2, true, false).0.unwrap();
    d.finish(second, Some(m43f_mono_fixture(t2, 10, "same", "speaker")), t2);
    assert!(speaker.same_route(&d.output(v, &c, t2).unwrap()), "same physical route can renew");
    let t3 = t + Duration::from_secs(8);
    let third = d.schedule(v, t3, true, false).0.unwrap();
    d.finish(third, Some(m43f_mono_fixture(t3, 11, "same", "headphones")), t3);
    assert!(!speaker.current(t3));
    let phones = d.output(v, &c, t3).unwrap();
    assert_eq!(phones.target.serial, 11);
    assert_eq!(phones.port.as_deref(), Some("headphones"));
    assert!(!speaker.same_route(&phones));
    assert!(d.output(v, &c, t3 + Duration::from_secs(6)).is_none(), "idle expiry");
    let expired = d.schedule(v, t3 + Duration::from_secs(6), false, false).0.unwrap();
    d.finish(expired, Some(m43f_mono_fixture(expired.1, 11, "same", "headphones")), expired.1);
    assert!(!phones.same_route(&d.output(v, &c, expired.1).unwrap()), "expiry breaks a held edge");
}

#[test]
fn w53_m43f_mono_failed_late_and_other_visit_reads_require_fresh_retry() {
    let t = Instant::now(); let v = (51, 42); let new = (52, 43);
    let mut d = MonoDemand::default(); let mut c = Controls::default();
    let job = d.schedule(v, t, false, false).0.unwrap();
    d.enter(new);
    d.finish(job, Some(m43f_mono_fixture(t, 10, "same", "speaker")), t);
    assert!(d.output(v, &c, t).is_none() && d.output(new, &c, t).is_none());
    assert!(d.schedule(new, t, false, false).0.is_none(), "reopen cannot flood the worker");
    let t2 = t + Duration::from_secs(2);
    let retry = d.schedule(new, t2, false, false).0.unwrap();
    let late = t2 + Duration::from_secs(3);
    d.finish(retry, Some(m43f_mono_fixture(t2, 10, "same", "speaker")), late);
    assert!(d.output(new, &c, late).is_none(), "delayed completion is not fresh evidence");
    assert!(d.schedule(new, late, false, false).0.is_none(), "cooldown after failure");
    let retry = d.schedule(new, late + Duration::from_secs(2), false, false).0.unwrap();
    let mut malformed = m43f_mono_fixture(retry.1, 10, "same", "speaker");
    malformed.1.port = Some("different".into());
    d.finish(retry, Some(malformed), retry.1);
    assert!(d.output(new, &c, retry.1).is_none());
    let retry = d.schedule(new, retry.1 + Duration::from_secs(2), false, false).0.unwrap();
    d.finish(retry, Some(m43f_mono_fixture(retry.1, 11, "same", "headphones")), retry.1);
    let fresh = d.output(new, &c, retry.1).unwrap();
    c.pending_audio = true; assert!(d.output(new, &c, retry.1).is_none());
    c.pending_audio = false; c.switching = true; assert!(d.output(new, &c, retry.1).is_none());
    c.switching = false; c.audio_error = true; assert!(d.output(new, &c, retry.1).is_none());
    c.audio_error = false; c.loading = true; assert!(d.output(new, &c, retry.1).is_none());
    c.loading = false; c.unavailable = true; assert!(d.output(new, &c, retry.1).is_none());
    c.unavailable = false;
    d.enter((53, 44));
    assert!(!fresh.current(retry.1) && d.output(new, &c, retry.1).is_none());
}

#[test]
fn w53_m43f_mono_managed_job_is_private_after_cold_entry_and_after_fast_cutover() {
    let t = Instant::now(); let v = (51, 42);
    let mut s = State::default();
    s.refresh.last = Some(t);
    let job = s.mono_demand.schedule(v, t, false, false).0.unwrap();
    s.queued.read_mono_output = Some(job);
    s.queued.read_radios = true;
    let (work, ag, lg) = s.next_slow();
    assert_eq!(work.read_mono_output, Some(job));
    assert!(!work.read_audio && !work.read_mixer && !work.read_radios && work.audio.is_none());
    assert!(s.settings_audio_yield && s.queued.read_radios);
    s.complete_slow(Report { mono_output: Some(m43f_mono_fixture(t, 10, "same", "speaker")),
        ..Default::default() }, ag, lg);
    let published = s.cached_at(t).controls;
    let old = s.mono_demand.output(v, &published, t).unwrap();
    assert!(s.report.audio.is_none() && s.report.settings_output.is_none() && s.queued.audio.is_none()
        && s.audio_at.is_none(), "private read cannot authorize shared writes or hotplug policy");
    let t2 = t + Duration::from_secs(4);
    let job = s.mono_demand.schedule(v, t2, true, false).0.unwrap();
    s.queued.read_mono_output = Some(job);
    let (_, ag, lg) = s.next_slow();
    s.active_fast = Job { read_levels:true, ..Default::default() };
    s.complete_fast(Report::default());
    s.complete_slow(Report { mono_output: Some(m43f_mono_fixture(t, 11, "same", "headphones")),
        ..Default::default() }, ag, lg);
    assert!(!old.current(t) && s.mono_demand.output(v, &s.cached_at(t).controls, t).is_none());
}

#[test]
fn w52_settings_audio_pair_isolated_before_passive_scan_then_yields() {
    use audio_mixer::{SettingsAudioKind, SettingsAudioNode, SettingsAudioServer, SettingsAudioTarget};
    let now = Instant::now();
    let mut s = State::default();
    s.refresh.last = Some(now);
    s.queued.read_sysfs = true;
    s.queued.read_radios = true;
    s.queued.queued_at = Some(now);
    let old = s.cached_at(now).controls;
    let (first, _) = s.queue_settings_audio(now, true, true, None, &old);
    assert_eq!(first.output_generation, 0);
    assert!(first.output_pending && first.mixer_pending && !first.waiting_before);
    assert!(!first.output_projection_current && !first.mixer_projection_current);
    let (job, ag, lg) = s.next_slow();
    assert!(job.read_settings_output && job.read_audio && job.read_mixer && job.read_settings_mixer);
    assert!(!job.read_sysfs && !job.read_radios && !job.read_wifi);
    assert_eq!(job.queued_at, Some(now));
    assert!(s.settings_audio_yield && s.queued.read_sysfs && s.queued.read_radios);
    let (waiting, _) = s.queue_settings_audio(now, true, true, None, &old);
    assert!(waiting.output_pending && waiting.mixer_pending && waiting.waiting_before);
    assert!(!s.queued.read_audio && !s.queued.read_mixer, "no duplicate read while first pair runs");
    let server = SettingsAudioServer { cookie: 1, socket_device: 2, socket_inode: 3 };
    let target = SettingsAudioTarget { server, kind: SettingsAudioKind::Output, index: 4, serial: 50, name: "same".into() };
    let managed = Target::PulsePort { name: "same".into(), index: 4, port: "speaker".into() };
    let output = Output { target: managed.clone(), label: "fixture".into() };
    let epoch = Controls::settings_output_epoch();
    let sampled = Instant::now();
    let witness = SettingsOutputWitness { target: target.clone(), port: Some("speaker".into()),
        managed, host_epoch: epoch, observed_at: sampled };
    let mic = MixerSnapshot { mic_target: Some(Target::Wire { id: 17, serial: 60, name: "mic".into() }),
        mic_source_id: Some("wire:17:60:mic".into()), mic_volume_pct: Some(45), mic_muted: Some(false), ..Default::default() };
    s.complete_slow(Report { audio: Some(Audio { current: output.clone(), outputs: vec![output], volume: 41, muted: false }),
        settings_output: Some(witness), mixer: Some(mic), mixer_sampled_at: Some(sampled), ..Default::default() }, ag, lg);
    let after = Instant::now();
    let (stale, _) = s.queue_settings_audio(after, true, true, None, &old);
    assert_eq!(stale.output_generation, 1);
    assert!(!stale.waiting_before && !stale.output_pending && !stale.mixer_pending);
    assert!(!stale.output_projection_current && !stale.mixer_projection_current, "old UI frame cannot adopt new generation");
    let fresh = s.cached_at(after);
    let (matched, _) = s.queue_settings_audio(after, true, false, None, &fresh.controls);
    assert!(matched.output_projection_current && matched.mixer_projection_current);
    let mut graph_out = SettingsAudioNode { target: target.clone(), label: "fixture".into(), volume: Some(41),
        mute: Some(false), is_default: true, active_profile: None, profiles: vec![] };
    let mut graph_mic = SettingsAudioNode { target: SettingsAudioTarget { server, kind: SettingsAudioKind::Input,
        index: 9, serial: 60, name: "mic".into() }, label: "mic".into(), volume: Some(45), mute: Some(false),
        is_default: true, active_profile: None, profiles: vec![] };
    let port = Some("speaker".to_string());
    assert!(fresh.can_set_volume && fresh.can_set_mic);
    assert!(!fresh.controls.settings_output_matches(&graph_out, Some(&port), Some(epoch), Some(0), after));
    assert!(fresh.controls.settings_output_matches(&graph_out, Some(&port), Some(epoch), Some(1), after));
    assert!(fresh.controls.settings_mic_source_matches(&graph_mic));
    graph_out.target.serial += 1;
    assert!(!fresh.controls.settings_output_matches(&graph_out, Some(&port), Some(epoch), Some(1), after));
    graph_out.target.serial -= 1;
    assert!(!fresh.controls.settings_output_matches(&graph_out, Some(&Some("headphones".into())), Some(epoch), Some(1), after));
    graph_mic.target.serial += 1;
    assert!(!fresh.controls.settings_mic_source_matches(&graph_mic));
    assert!(!fresh.controls.settings_output_matches(&graph_out, Some(&port), Some(epoch), Some(1), sampled + Duration::from_secs(6)));
    fresh.controls.settings_output_lease.as_ref().unwrap().retire();
    assert!(!fresh.controls.settings_output_matches(&graph_out, Some(&port), Some(epoch), Some(1), after));
    // Even if a new pair is now due, the original remaining slow work gets
    // the next batch, preserving its age and preventing starvation.
    let later = after + Duration::from_secs(7);
    let (expired, _) = s.queue_settings_audio(later, true, true, None, &fresh.controls);
    assert!(expired.output_pending && expired.mixer_pending);
    assert!(!expired.mixer_projection_current);
    let (normal, _, _) = s.next_slow();
    assert!(normal.read_sysfs && normal.read_radios && normal.read_settings_output && normal.read_mixer);
    assert_eq!(normal.queued_at, Some(now));
    assert!(!s.settings_audio_yield);
}

#[test]
fn w52_settings_audio_completed_missing_identity_is_not_an_inflight_read() {
    let now = Instant::now();
    let mut s = State::default();
    s.refresh.last = Some(now);
    let old = s.cached_at(now).controls;
    let (queued, _) = s.queue_settings_audio(now, true, true, None, &old);
    assert!(queued.output_pending && queued.mixer_pending);
    let (_, ag, lg) = s.next_slow();
    let sample = Instant::now();
    // Completed read-only backend reports can legitimately have no verified
    // endpoint. A sampled empty mixer is different from a pending read.
    s.complete_slow(Report { mixer: Some(MixerSnapshot::default()), mixer_sampled_at: Some(sample),
        audio_error: true, ..Default::default() }, ag, lg);
    let after = Instant::now();
    let published = s.cached_at(after);
    let (done, _) = s.queue_settings_audio(after, true, true, None, &published.controls);
    assert!(!done.waiting_before && !done.output_pending && !done.mixer_pending);
    assert!(!done.output_projection_current && !done.mixer_projection_current);
    assert!(!published.can_set_volume && !published.can_set_mic);
    let (retry, _) = s.queue_settings_audio(after + Duration::from_secs(2), true, true, None, &published.controls);
    assert!(retry.output_pending && retry.mixer_pending && !retry.waiting_before);
}

#[test]
fn w52_settings_output_join_requires_exact_peer_namespace_serial_port_generation_and_levels() {
    use audio_mixer::{SettingsAudioServer,SettingsAudioKind,SettingsAudioTarget,SettingsAudioNode};
    let server=SettingsAudioServer{cookie:9,socket_device:7,socket_inode:8};
    let target=SettingsAudioTarget{server,kind:SettingsAudioKind::Output,index:4,serial:50,name:"same".into()};
    let raw=r#"[{"name":"same","index":4,"properties":{"object.serial":"50"},"active_port":{"name":"speaker"}}]"#;
    let port=Controls::settings_output_port(raw,&target);
    assert_eq!(port,Some(Some("speaker".into())));
    assert_eq!(Controls::settings_output_port(&raw.replace("speaker","headphones"),&target),Some(Some("headphones".into())));
    assert_eq!(Controls::settings_output_port(&raw.replace("\"50\"","\"51\""),&target),None);
    let duplicate=r#"[{"name":"same","index":4,"properties":{"object.serial":"50"},"active_port":"speaker"},{"name":"other","index":8,"properties":{"object.serial":"50"},"active_port":"other"}]"#;
    assert!(Controls::settings_output_port(duplicate,&target).is_none());
    let unknown=r#"[{"name":"same","index":4,"properties":{"object.serial":"50"}}]"#;
    assert!(Controls::settings_output_port(unknown,&target).is_none());
    let portless=r#"[{"name":"same","index":4,"properties":{"object.serial":"50"},"active_port":null,"ports":[]}]"#;
    assert_eq!(Controls::settings_output_port(portless,&target),Some(None));
    let now=Instant::now();
    let epoch=Controls::settings_output_epoch();
    let managed=Target::PulsePort{name:"same".into(),index:4,port:"speaker".into()};
    let mut controls=Controls::default();
    controls.current=Some(Output{target:managed.clone(),label:"fixture".into()});
    controls.raw_volume=Some(0);
    controls.qam_observed_output_muted=Some(false);
    controls.settings_output_generation=7;
    controls.settings_output_lease=Some(SettingsOutputLease::new());
    controls.settings_output=Some(SettingsOutputWitness{target:target.clone(),port:Some("speaker".into()),
        managed:managed.clone(),host_epoch:epoch,observed_at:now});
    let node=SettingsAudioNode{target:target.clone(),label:"fixture".into(),volume:Some(0),
        mute:Some(false),is_default:true,active_profile:None,profiles:vec![]};
    assert!(controls.settings_output_matches(&node,port.as_ref(),Some(epoch),Some(7),now));
    assert!(!controls.settings_output_matches(&node,port.as_ref(),Some(epoch.wrapping_add(1)),Some(7),now));
    assert!(!controls.settings_output_matches(&node,port.as_ref(),Some(epoch),Some(6),now));
    assert!(!controls.settings_output_matches(&node,None,Some(epoch),Some(7),now));
    assert!(!controls.settings_output_matches(&node,port.as_ref(),Some(epoch),Some(7),now+Duration::from_secs(6)));
    let mut foreign=node.clone();foreign.target.server.cookie=10;
    assert!(!controls.settings_output_matches(&foreign,port.as_ref(),Some(epoch),Some(7),now));
    foreign=node.clone();foreign.target.serial=51;
    assert!(!controls.settings_output_matches(&foreign,port.as_ref(),Some(epoch),Some(7),now));
    foreign=node.clone();foreign.volume=None;
    assert!(!controls.settings_output_matches(&foreign,port.as_ref(),Some(epoch),Some(7),now));
    controls.current.as_mut().unwrap().target=Target::Wire{id:4,serial:50,name:"same".into()};
    assert!(!controls.settings_output_matches(&node,port.as_ref(),Some(epoch),Some(7),now));
    controls.current.as_mut().unwrap().target=managed;
    controls.settings_output_generation=8; // observed A -> B -> A, same labels
    assert!(!controls.settings_output_matches(&node,port.as_ref(),Some(epoch),Some(7),now));
    assert!(controls.settings_output_matches(&node,port.as_ref(),Some(epoch),Some(8),now));
    controls.settings_output_lease.as_ref().unwrap().retire();
    assert!(!controls.settings_output_matches(&node,port.as_ref(),Some(epoch),Some(8),now));
}

#[test]
fn w53_m34k_mono_projects_only_a_current_pinned_physical_default() {
    use audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
    let now = Instant::now();
    let target = SettingsAudioTarget {
        server: SettingsAudioServer { cookie:7, socket_device:9, socket_inode:11 },
        kind: SettingsAudioKind::Output, index:5, serial:50, name:"alsa_output.speaker".into(),
    };
    let managed = Target::PulsePort { name:target.name.clone(), index:5, port:"speaker".into() };
    let mut c = Controls::default();
    c.current = Some(Output { target:managed.clone(), label:"same".into() });
    c.raw_volume = Some(83);
    c.qam_observed_output_muted = Some(false);
    assert!(c.mono_output_witness(now).is_none(), "displayed route alone is not a witness");
    c.settings_output = Some(SettingsOutputWitness { target, managed, port:Some("speaker".into()),
        host_epoch:Controls::settings_output_epoch(), observed_at:now });
    c.settings_output_lease = Some(SettingsOutputLease::new());
    let first = c.mono_output_witness(now).unwrap();
    assert!(c.mono_output_witness(now + Duration::from_secs(6)).is_none());
    c.settings_output.as_mut().unwrap().port = Some("headphones".into());
    assert!(c.mono_output_witness(now).is_none(), "same index/serial cannot select another port");
    c.settings_output.as_mut().unwrap().port = Some("speaker".into());
    c.settings_output_lease.take().unwrap().retire();
    assert!(!first.current(now) && c.mono_output_witness(now).is_none());
    c.settings_output_lease = Some(SettingsOutputLease::new());
    let new = c.mono_output_witness(now).unwrap();
    assert!(!first.same_route(&new), "reappearance cannot renew the held gesture");
    c.pending_audio = true;
    assert!(c.mono_output_witness(now).is_none());
}

#[test]
fn w52_settings_output_observed_same_index_replacement_retires_only_its_lease() {
    use audio_mixer::{SettingsAudioTarget,SettingsAudioKind,SettingsAudioServer};
    let epoch=Controls::settings_output_epoch();
    let target=Target::Pulse{name:"same".into(),index:4};
    let audio=Audio{current:Output{target:target.clone(),label:"fixture".into()},outputs:vec![
        Output{target:target.clone(),label:"fixture".into()}],volume:41,muted:false};
    let proof=|serial|SettingsOutputWitness{target:SettingsAudioTarget{
        server:SettingsAudioServer{cookie:1,socket_device:2,socket_inode:3},
        kind:SettingsAudioKind::Output,index:4,serial,name:"same".into()},
        port:None,managed:target.clone(),host_epoch:epoch,observed_at:Instant::now()};
    let mut s=State::default();
    let mut publish=|state:&mut State,serial| {
        state.active=Job{read_audio:true,read_settings_output:true,..Default::default()};
        state.complete(Report{audio:Some(audio.clone()),settings_output:Some(proof(serial)),..Default::default()});
    };
    publish(&mut s,50);
    let a=s.settings_output_lease.as_ref().unwrap().clone();
    let prior_generation=s.settings_output_generation;
    let qam=s.qam_route_generation;
    publish(&mut s,51);
    assert!(!a.live());
    assert_ne!(s.settings_output_generation,prior_generation);
    assert_eq!(s.qam_route_generation,qam,"do not change QAM's existing route ownership");
    let b=s.settings_output_lease.as_ref().unwrap().clone();
    publish(&mut s,50);
    assert!(!a.live() && !b.live(),"ABA cannot revive either old ticket");
    assert!(s.settings_output_lease.as_ref().unwrap().live());
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Backlight {
    path: PathBuf,
    max: u32,
}

impl Backlight {
    fn uses_perceptual_curve(&self) -> bool {
        self.max > 100
    }

    fn curve(&self) -> BacklightCurve {
        if self.max == ODIN3_MAX_BRIGHTNESS {
            BacklightCurve::odin3()
        } else {
            BacklightCurve::new(self.max)
        }
    }

    fn raw_target(&self, percent: u8) -> u32 {
        if self.max == 0 {
            return 0;
        }
        if self.uses_perceptual_curve() {
            return self.curve().percent_to_raw(percent);
        }
        ((u64::from(percent.clamp(5, 100)) * u64::from(self.max) + 50) / 100)
            .clamp(1, u64::from(self.max)) as u32
    }

    #[cfg(test)]
    fn quantized_percent(&self, percent: u8) -> u8 {
        if self.max == 0 {
            return percent.clamp(5, 100);
        }
        if self.uses_perceptual_curve() {
            return self.curve().raw_to_percent(self.raw_target(percent));
        }
        super::scale_brightness_percent(self.raw_target(percent).into(), self.max.into())
    }

    // A 5% pad step can round straight back to the same hardware level.
    // Show the reachable level immediately so repeats can build on it.
    pub(crate) fn step_level_target(&self, shown: Option<u8>, delta: i8) -> Option<u8> {
        let current = shown?;
        if delta == 0 { return None; }
        let requested = (i16::from(current) + 5 * i16::from(delta.signum())).clamp(5, 100) as u8;
        if current == requested || (delta < 0 && current <= 5) { return None; }
        self.level_target(Some(current), requested, false)
    }

    pub(crate) fn level_target(&self, shown: Option<u8>, requested: u8, absolute: bool) -> Option<u8> {
        let shown = shown?;
        if self.max == 0 {
            return None;
        }
        let requested = requested.clamp(5, 100);
        if absolute || self.max > 20 {
            return Some(requested);
        }
        let max = u64::from(self.max);
        if shown == requested {
            return None;
        }
        let raw = (u64::from(shown) * max + 50) / 100;
        let next = if requested > shown { (raw + 1).min(max) } else { raw.saturating_sub(1).max(1) };
        (next != raw).then(|| super::scale_brightness_percent(next, max).clamp(5, 100))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Light {
    id: Backlight,
    raw: u32,
    writable: bool,
}

impl Light {
    fn matches_write(&self, key: &Backlight, seen_raw: Option<u32>) -> bool {
        self.id == *key && self.writable && seen_raw.is_none_or(|raw| self.raw == raw)
    }

    fn percent(&self) -> u8 {
        if self.id.uses_perceptual_curve() {
            self.id.curve().raw_to_percent(self.raw)
        } else {
            super::scale_brightness_percent(self.raw.into(), self.id.max.into())
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RadioState {
    #[default]
    Unknown,
    Unavailable,
    Off,
    On,
}

/// Only a QAM radio power command creates this receipt. Passive refreshes,
/// association/scan jobs and commands from other surfaces do not replace it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct QamRadioReceipt {
    id: u64,
    deadline: Instant,
    // Ok(None) is accepted and pending, never confirmation.
    result: Result<Option<bool>, RadioError>,
}

impl QamRadioReceipt {
    fn current(self, now: Instant) -> Self {
        if self.result == Ok(None) && now >= self.deadline {
            Self { result: Err(RadioError::Unconfirmed), ..self }
        } else {
            self
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Radios {
    pub wifi: RadioState,
    pub bluetooth: RadioState,
    pub airplane_mode: RadioState,
    pub ssh_active: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RadioRequest {
    Wifi(bool),
    Bluetooth(bool),
    Airplane(bool),
}

impl RadioRequest {
    fn affects_wifi(self) -> bool {
        matches!(self, Self::Wifi(_) | Self::Airplane(_))
    }

    fn affects_bluetooth(self) -> bool {
        matches!(self, Self::Bluetooth(_) | Self::Airplane(_))
    }

    fn disables_wifi(self) -> bool {
        matches!(self, Self::Wifi(false) | Self::Airplane(true))
    }

    fn current_state(self, radios: &Radios) -> RadioState {
        match self {
            Self::Wifi(_) => radios.wifi,
            Self::Bluetooth(_) => radios.bluetooth,
            Self::Airplane(_) => radios.airplane_mode,
        }
    }

    fn satisfied_by(self, radios: &Radios) -> bool {
        let want = |on: bool| if on { RadioState::On } else { RadioState::Off };
        match self {
            Self::Wifi(on) => radios.wifi == want(on),
            Self::Bluetooth(on) => radios.bluetooth == want(on),
            Self::Airplane(on) => radios.airplane_mode == want(on),
        }
    }
}

/// Admission is not hardware success. A busy/stale submission never replaces
/// the outstanding request or its receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum QamMixerSubmit {
    Accepted { request_id: u64 },
    Busy,
    RejectedStale,
}

impl QamMixerSubmit {
    pub(in crate::bigpicture) fn accepted_request_id(self) -> Option<u64> {
        match self {
            Self::Accepted { request_id } => Some(request_id),
            _ => None,
        }
    }

    pub(in crate::bigpicture) fn is_busy(self) -> bool {
        self == Self::Busy
    }
}

type ObservedMixerLevels = (Option<u8>, Option<bool>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum QamMixerEndpoint {
    Track { id: String, original: PulseStreamReceipt, app_identity: audio_mixer::PulseAppIdentity },
    Microphone { target: Target, source_id: String },
}

impl QamMixerEndpoint {
    fn observe(&self, snap: &MixerSnapshot) -> Option<ObservedMixerLevels> {
        match self {
            Self::Track { id, original, app_identity } if snap.stream_backend == Some(StreamBackend::ObservedPulseSinkInput) => {
                let mut matches = snap.streams.iter().filter(|stream| stream.stream_id == *id);
                let stream = matches.next()?;
                if matches.next().is_some()
                    || original.track_owner.is_none()
                    || &stream.app_identity != app_identity
                    || !stream.pulse_receipt.is_some_and(|now| original.same_track(now))
                    || snap.streams.iter().filter(|s| s.pulse_receipt.is_some_and(
                        |r| r.serial == original.serial
                    )).count() != 1
                {
                    return None;
                }
                Some((stream.observed_pulse_volume(), stream.observed_pulse_mute()))
            }
            Self::Microphone { target, source_id }
                if snap.verified_mic_target() == Some(target)
                    && snap.mic_source_id.as_deref() == Some(source_id.as_str()) =>
            {
                Some((snap.mic_volume_pct, snap.mic_muted))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QamMixerOutcome {
    Accepted,
    Confirmed(ObservedMixerLevels),
    RejectedStale,
    TimedOut,
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct QamMixerReceipt {
    request_id: u64,
    invocation_generation: u64,
    endpoint: QamMixerEndpoint,
    outcome: QamMixerOutcome,
}

impl QamMixerReceipt {
    pub(in crate::bigpicture) fn request_id(&self) -> u64 { self.request_id }
    pub(in crate::bigpicture) fn is_pending(&self) -> bool { self.outcome == QamMixerOutcome::Accepted }
    pub(in crate::bigpicture) fn is_timed_out(&self) -> bool { self.outcome == QamMixerOutcome::TimedOut }
    pub(in crate::bigpicture) fn is_rejected_stale(&self) -> bool { self.outcome == QamMixerOutcome::RejectedStale }
    pub(in crate::bigpicture) fn is_unconfirmed(&self) -> bool { self.outcome == QamMixerOutcome::Unconfirmed }
    pub(in crate::bigpicture) fn confirmed_levels(&self) -> Option<(Option<u8>, Option<bool>)> {
        match self.outcome {
            QamMixerOutcome::Confirmed(levels) => Some(levels),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct QamMixerTicket {
    receipt: QamMixerReceipt,
    lease: Arc<std::sync::atomic::AtomicBool>,
    admitted: Instant,
    sample: Instant,
    before: ObservedMixerLevels,
    change: TrackChange,
}

impl QamMixerTicket {
    fn deadline(&self) -> Instant {
        (self.admitted + MIXER_WRITE_WINDOW).min(self.sample + MIXER_SAMPLE_VALID)
    }

    fn scalar_levels_match(&self, gain: Option<u8>, muted: Option<bool>) -> bool {
        match self.change {
            TrackChange::Volume(want) =>
                gain.is_some_and(|actual| if want == 0 { actual == 0 } else { actual.abs_diff(want) <= 1 })
                    && muted == self.before.1,
            TrackChange::Mute { set, .. } =>
                muted == Some(set) && gain == self.before.0,
        }
    }

    // Existing isolated scalar receipt fixtures exercise lease, route and
    // expiry classification without running a native command. Keep those
    // assertions, but never use this scalar-only entry to confirm a real track.
    #[cfg(test)]
    fn report(&self, now: Instant, wrote_and_checked: bool, sample: Option<&MixerSnapshot>) -> QamMixerReceipt {
        self.report_matching(now, sample, |gain, muted|
            wrote_and_checked && self.scalar_levels_match(gain, muted))
    }

    fn report_from_worker(
        &self, now: Instant, wrote_and_checked: bool, sample: Option<&MixerSnapshot>,
        track_intent: Option<&Intent>,
    ) -> QamMixerReceipt {
        self.report_matching(now, sample, |gain, muted| wrote_and_checked && match &self.receipt.endpoint {
            QamMixerEndpoint::Track { id, original, app_identity } => {
                // The worker alone knows the exact peak-limited command and
                // independently verified native gain vector. Require its
                // admission-owned proof AND this independent publication.
                track_intent.is_some_and(|intent| intent.confirms_write(
                    self.receipt.request_id, self.receipt.invocation_generation,
                    id, *original, app_identity, self.change, self.before, (gain, muted)))
            }
            QamMixerEndpoint::Microphone { .. } => self.scalar_levels_match(gain, muted),
        })
    }

    fn report_matching(
        &self, now: Instant, sample: Option<&MixerSnapshot>,
        confirmed: impl FnOnce(Option<u8>, Option<bool>) -> bool,
    ) -> QamMixerReceipt {
        let mut receipt = self.receipt.clone();
        receipt.outcome = if !self.lease.load(Ordering::Acquire) {
            QamMixerOutcome::RejectedStale
        } else if now >= self.deadline() {
            QamMixerOutcome::TimedOut
        } else if let Some(snapshot) = sample {
            match receipt.endpoint.observe(snapshot) {
                Some((gain, muted)) if confirmed(gain, muted) => QamMixerOutcome::Confirmed((gain, muted)),
                Some(_) => QamMixerOutcome::Unconfirmed,
                None => QamMixerOutcome::RejectedStale,
            }
        } else {
            QamMixerOutcome::Unconfirmed
        };
        receipt
    }
}

const QAM_PULSE_ROUTE_VALID: Duration = Duration::from_secs(6);
const QAM_PULSE_ROUTE_RECHECK: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
struct QamPulseSink {
    identity: audio_mixer::SettingsAudioTarget,
    active_port: Option<String>,
    selectable_ports: Vec<String>,
}

#[derive(Clone, Debug)]
struct QamPulseRoute {
    peer: String,
    server: audio_mixer::SettingsAudioServer,
    epoch: u64,
    sampled_at: Instant,
    current: Target,
    sinks: Vec<QamPulseSink>,
}

impl QamPulseRoute {
    fn fresh(&self, now: Instant) -> bool {
        now.checked_duration_since(self.sampled_at).is_some_and(|age| age < QAM_PULSE_ROUTE_VALID)
    }

    fn same_devices(&self, newer: &Self) -> bool {
        self.peer == newer.peer && self.server == newer.server && self.epoch == newer.epoch
            && self.current == newer.current && self.sinks == newer.sinks
    }

    fn same_identity(&self, newer: &Self) -> bool {
        self.same_devices(newer) && self.fresh(newer.sampled_at)
    }

    fn endpoint(&self, target: &Target) -> Option<&QamPulseSink> {
        let (name, index, port) = match target {
            Target::Pulse { name, index } => (name, index, None),
            Target::PulsePort { name, index, port } => (name, index, Some(port)),
            Target::Wire { .. } => return None,
        };
        let mut matches = self.sinks.iter().filter(|sink| sink.identity.name == *name
            && sink.identity.index == *index
            && match port {
                Some(port) => sink.selectable_ports.contains(port) || (target == &self.current
                    && sink.active_port.as_ref() == Some(port)),
                None => sink.active_port.is_none() && sink.selectable_ports.is_empty(),
            });
        let only = matches.next()?;
        matches.next().is_none().then_some(only)
    }

    fn switch(&self, from: &Target, to: &Target, now: Instant) -> Option<QamPulseSwitch> {
        if from == to || &self.current != from || !self.fresh(now) {
            return None;
        }
        let source = self.endpoint(from)?;
        let destination = self.endpoint(to)?;
        let destination_port = match to {
            Target::PulsePort { port, .. } if destination.selectable_ports.contains(port) => Some(port.clone()),
            Target::Pulse { .. } => None,
            _ => return None,
        };
        Some(QamPulseSwitch {
            peer: self.peer.clone(),
            server: self.server,
            epoch: self.epoch,
            sampled_at: self.sampled_at,
            source: source.identity.clone(),
            destination: destination.identity.clone(),
            from: from.clone(),
            to: to.clone(),
            previous_destination_port: destination.active_port.clone(),
            destination_port,
        })
    }
}

// A projection for painting, not a writer ticket. The list always belongs to
// one native QAM invocation and expires even if no new snapshot is published.
#[derive(Clone, Debug)]
struct QamSwitchMenu {
    choices: Vec<Output>,
    sampled_at: Instant,
    epoch: u64,
    owner: Arc<std::sync::atomic::AtomicBool>,
}

impl PartialEq for QamSwitchMenu {
    fn eq(&self, other: &Self) -> bool {
        self.choices == other.choices && self.sampled_at == other.sampled_at
            && self.epoch == other.epoch && Arc::ptr_eq(&self.owner, &other.owner)
    }
}

impl QamSwitchMenu {
    fn project(proof: &QamPulseRoute, current: &Output, inventory: &[Output],
        owner: &Arc<std::sync::atomic::AtomicBool>, epoch: u64, now: Instant) -> Option<Self> {
        if !owner.load(Ordering::Acquire) || proof.epoch != epoch || !proof.fresh(now)
            || proof.current != current.target || !inventory.contains(current)
            || inventory.iter().filter(|o| o.target == current.target).count() != 1 { return None; }
        let mut choices = vec![current.clone()];
        choices.extend(inventory.iter().filter(|o| o.target != current.target
            && inventory.iter().filter(|other| other.target == o.target).count() == 1
            && proof.switch(&current.target, &o.target, now).is_some()).cloned());
        (choices.len() > 1).then(|| Self { choices, sampled_at: proof.sampled_at,
            epoch: proof.epoch, owner: Arc::clone(owner) })
    }

    fn live(&self, current: &Output, epoch: u64, now: Instant) -> Option<(&[Output], Duration)> {
        let age = now.checked_duration_since(self.sampled_at)?;
        (self.owner.load(Ordering::Acquire) && self.epoch == epoch && age < QAM_PULSE_ROUTE_VALID
            && self.choices.first() == Some(current))
            .then(|| (self.choices.as_slice(), QAM_PULSE_ROUTE_VALID - age))
    }
}


#[test]
fn w53_qam_switch_menu_requires_fresh_per_destination_pulse_evidence() {
    use audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
    let now = Instant::now();
    let owner = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let server = SettingsAudioServer { cookie: 31, socket_device: 7, socket_inode: 8 };
    let out = |index, name: &str| Output { target: Target::Pulse { index, name: name.into() },
        label: if index == 1 { "Current" } else { "Studio" }.into() };
    let sink = |index, name: &str, serial| QamPulseSink {
        identity: SettingsAudioTarget { server, kind: SettingsAudioKind::Output, index, serial, name: name.into() },
        active_port: None, selectable_ports: Vec::new() };
    let current = out(1, "internal");
    let a = out(2, "a");
    let b = out(3, "b");
    let inventory = vec![current.clone(), a.clone(), b.clone()];
    let mut proof = QamPulseRoute { peer: "fixture".into(), server, epoch: 5, sampled_at: now,
        current: current.target.clone(), sinks: vec![sink(1, "internal", 11), sink(3, "b", 13)] };
    let project = |p: &QamPulseRoute, at, epoch| QamSwitchMenu::project(p, &current, &inventory, &owner, epoch, at);
    let menu = project(&proof, now, 5).unwrap();
    assert_eq!(menu.live(&current, 5, now).unwrap().0, &[current.clone(), b.clone()]);
    assert!(menu.live(&current, 5, now + QAM_PULSE_ROUTE_VALID).is_none());
    assert!(menu.live(&current, 6, now).is_none());
    assert!(project(&proof, now, 6).is_none());
    assert!(project(&proof, now + QAM_PULSE_ROUTE_VALID, 5).is_none());
    proof.sinks.push(sink(2, "a", 12));
    assert_eq!(project(&proof, now, 5).unwrap().choices, inventory);
    proof.sinks.push(sink(2, "a", 121)); // ambiguous A is not permission, B still is.
    assert_eq!(project(&proof, now, 5).unwrap().choices, vec![current.clone(), b]);
    proof.sinks.truncate(1);
    assert!(project(&proof, now, 5).is_none());
    owner.store(false, Ordering::Release);
    assert!(menu.live(&current, 5, now).is_none());
}

#[derive(Clone, Debug)]
struct QamPulseSwitch {
    peer: String,
    server: audio_mixer::SettingsAudioServer,
    epoch: u64,
    sampled_at: Instant,
    source: audio_mixer::SettingsAudioTarget,
    destination: audio_mixer::SettingsAudioTarget,
    from: Target,
    to: Target,
    previous_destination_port: Option<String>,
    destination_port: Option<String>,
}

impl QamPulseSwitch {
    fn live(&self, now: Instant) -> bool {
        now.checked_duration_since(self.sampled_at).is_some_and(|age| age < QAM_PULSE_ROUTE_VALID)
    }
}

/// The QAM master route is separate from microphone and app-stream receipts.
#[derive(Clone, Debug, PartialEq, Eq)]
struct QamOutputReceipt {
    key: QamOutputKey,
    observed_route: u64,
    outcome: QamOutputOutcome,
}

#[derive(Clone, Debug)]
struct QamOutputTicket {
    key: QamOutputKey,
    invocation: Arc<std::sync::atomic::AtomicBool>,
    route: Arc<std::sync::atomic::AtomicBool>,
    deadline: Instant,
    before: Option<(u16, bool)>,
    pulse_switch: Option<QamPulseSwitch>,
}

impl QamOutputTicket {
    fn live(&self, now: Instant) -> bool {
        now < self.deadline && self.invocation.load(Ordering::Acquire)
            && self.route.load(Ordering::Acquire)
            && self.pulse_switch.as_ref().is_none_or(|switch| switch.live(now))
    }

    fn outcome(&self, now: Instant, ok: bool, readback: Option<&Audio>) -> QamOutputOutcome {
        if !self.invocation.load(Ordering::Acquire) || !self.route.load(Ordering::Acquire) {
            QamOutputOutcome::Stale
        } else if self.live(now) && ok && readback.is_some_and(|a| {
            a.current.target == self.key.to.target
                && (self.key.from == self.key.to || a.outputs.iter().any(|o| o.target == self.key.to.target))
        }) {
            QamOutputOutcome::Confirmed
        } else {
            QamOutputOutcome::Unconfirmed
        }
    }
}

/// One locked Settings read-admission observation. Only real queued/active
/// reads count as pending; generation is from the same worker state, not a
/// newly minted graph authority or a request receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct SettingsAudioReads {
    pub(in crate::bigpicture) output_generation: u64,
    pub(in crate::bigpicture) output_pending: bool,
    pub(in crate::bigpicture) mixer_pending: bool,
    // A read already outstanding before this turn is not a reason to reissue
    // the graph. A new due read in this turn can accompany one fresh graph.
    pub(in crate::bigpicture) waiting_before: bool,
    /// A previously published frame may predate a completion that occurred
    /// before this lock acquisition. It cannot authorize a later identity.
    pub(in crate::bigpicture) output_projection_current: bool,
    pub(in crate::bigpicture) mixer_projection_current: bool,
}

/// Current confirmed playback output identity for navigation feedback only.
/// Tracks only the active default output (target plus optional confirmed
/// server/port identity), never unrelated outputs in the inventory, and grants
/// no new write authority to QAM or Mono.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NavPlaybackEndpoint {
    target: Target,
    settings_identity: Option<(audio_mixer::SettingsAudioTarget, Option<String>, u64)>,
    qam_identity: Option<(
        String,
        audio_mixer::SettingsAudioServer,
        u64,
        audio_mixer::SettingsAudioTarget,
        Option<String>,
    )>,
}

impl NavPlaybackEndpoint {
    fn from_observation(
        audio: &Audio,
        settings_output: Option<&SettingsOutputWitness>,
        qam_pulse: Option<&QamPulseRoute>,
    ) -> Self {
        let settings_identity = settings_output
            .filter(|proof| proof.managed == audio.current.target)
            .map(|proof| (proof.target.clone(), proof.port.clone(), proof.host_epoch));
        let qam_identity = qam_pulse
            .filter(|route| route.current == audio.current.target)
            .and_then(|route| {
                let sink = route.endpoint(&route.current)?;
                Some((
                    route.peer.clone(),
                    route.server,
                    route.epoch,
                    sink.identity.clone(),
                    sink.active_port.clone(),
                ))
            });
        Self {
            target: audio.current.target.clone(),
            settings_identity,
            qam_identity,
        }
    }

    fn same_current_endpoint(&self, newer: &Self) -> bool {
        if self.target != newer.target {
            return false;
        }
        if let (Some(old), Some(new)) = (&self.settings_identity, &newer.settings_identity)
            && old != new
        {
            return false;
        }
        if let (Some(old), Some(new)) = (&self.qam_identity, &newer.qam_identity)
            && old != new
        {
            return false;
        }
        true
    }

    fn merge_from(&mut self, newer: Self) {
        if newer.settings_identity.is_some() {
            self.settings_identity = newer.settings_identity;
        }
        if newer.qam_identity.is_some() {
            self.qam_identity = newer.qam_identity;
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Controls {
    pub current: Option<Output>,
    pub outputs: Vec<Output>,
    qam_switch_menu: Option<QamSwitchMenu>,
    pub light: Option<Backlight>,
    pub light_raw: Option<u32>,
    pub(crate) light_observation_revision: u64,
    pub(crate) light_route_revision: u64,
    pub raw_volume: Option<u16>,
    qam_observed_output_muted: Option<bool>,
    decky_audio_observed_at: Option<Instant>,
    settings_output: Option<SettingsOutputWitness>,
    settings_output_generation: u64,
    settings_output_lease: Option<SettingsOutputLease>,
    // Visible transition used by existing passive completion repaint even on failure.
    settings_output_read_pending: bool,
    pub pending_audio: bool,
    pub pending_light: bool,
    pub switching: bool,
    pub audio_error: bool,
    pub light_error: bool,
    pub unavailable: bool,
    pub loading: bool,
    pub radios: Radios,
    /// Aggregate write interlock, not a reason to hide the other radio's readback.
    pub pending_radio: bool,
    pending_wifi_radio: bool,
    pending_bluetooth_radio: bool,
    pub radio_error: RadioError,
    bt_quick_issue: Option<BtQuickIssue>,
    bt_quick_is_primary: bool,
    bt_quick_in_flight: bool,
    qam_radio_receipt: Option<QamRadioReceipt>,
    qam_explicit_airplane: Option<(bool, NetworkObservation)>,
    pub app_streams: Vec<AppAudioStream>,
    pub(in crate::bigpicture) app_stream_backend: Option<StreamBackend>,
    pub mic_source_id: Option<String>,
    pub(in crate::bigpicture) mic_endpoint: Option<Target>,
    pub mic_volume_pct: Option<u8>,
    pub mic_muted: Option<bool>,
    qam_mic_read_pending: bool,
    qam_mic_absent: bool,
    pub pending_mixer: bool,
    qam_mixer_receipt: Option<QamMixerReceipt>,
    track_route_revision: u64,
    global_track_route_revision: u64,
    track_loss_revisions: std::collections::BTreeMap<u32, u64>,
    qam_output_receipt: Option<QamOutputReceipt>,
    qam_route_generation: u64,
    nav_output_route: Option<u64>,
    pub bt_audio_cards: Vec<BluetoothAudioCardInfo>,
    pub wifi_networks: Vec<WifiNetwork>,
    pub wifi_scan_epoch: u64,
    pub wifi_receipt_epoch: u64,
    pub wifi_scan_device_ready: bool,
    pub saved_wifi: Vec<SavedWifiNetwork>,
    pub wifi_detail: Option<WifiConnectionDetail>,
    pub(crate) wifi_network_details: Option<WifiNetworkDetails>,
    scoped_wifi_readback: Option<(ScopedWifiReadback, Instant)>,
    ethernet_readback: Option<EthernetReadback>,
    ethernet_sampled_at: Option<Instant>,
    default_route_interfaces: [DefaultRoute<String>; 2],
    connected_details_association: Option<(String, u64)>,
    /// Aggregate picker/serialization interlock, including discovery scans.
    pub wifi_busy: bool,
    /// A queued or active association/profile mutation, not discovery/readback.
    pub(super) wifi_change_pending: bool,
    pub wifi_status: Option<String>,
    wifi_scanning: bool,
    wifi_hidden_join_pending: bool,
    wifi_join_reply: Option<WifiJoinReply>,
    wifi_disconnect_ticket: Option<u64>,
}

#[cfg(test)]
#[test]
fn w52_decky_observed_output_mute_never_uses_optimistic_or_expired_state() {
    let now = Instant::now();
    let mut controls = Controls {
        current: Some(Output { target: Target::Wire { id: 8, serial: 42, name: "fixture".into() },
            label: "Fixture".into() }),
        qam_observed_output_muted: Some(true),
        decky_audio_observed_at: Some(now),
        ..Default::default()
    };
    assert_eq!(controls.decky_output_mute(now, None), Some(true));
    controls.qam_observed_output_muted = Some(false);
    assert_eq!(controls.decky_output_mute(now, Some(now)), Some(false));
    assert_eq!(controls.decky_output_mute(now + Duration::from_secs(5), None), None);
    assert_eq!(controls.decky_output_mute(now, Some(now + Duration::from_millis(1))), None);
    for (switching, pending_audio, audio_error, unavailable, loading) in [
        (true,false,false,false,false), (false,true,false,false,false),
        (false,false,true,false,false), (false,false,false,true,false),
        (false,false,false,false,true),
    ] {
        let uncertain = Controls { switching, pending_audio, audio_error, unavailable, loading, ..controls.clone() };
        assert_eq!(uncertain.decky_output_mute(now, None), None);
    }
    controls.current = None;
    assert_eq!(controls.decky_output_mute(now, None), None);
}

#[cfg(test)]
#[test]
fn m29ye_nav_output_route_tracks_current_endpoint_only_across_inventory_and_unknown() {
    let now = Instant::now();
    let out_a = Output {
        target: Target::Wire { id: 10, serial: 101, name: "alsa_output.internal".into() },
        label: "Internal Speakers".into(),
    };
    let out_b = Output {
        target: Target::Wire { id: 20, serial: 202, name: "bluez_output.headset".into() },
        label: "Synthetic Headset".into(),
    };
    let mut s = State::default();
    s.refresh.last = Some(now);
    let mut report = Report {
        audio: Some(Audio { current: out_a.clone(), outputs: vec![out_a.clone(), out_b.clone()], volume: 50, muted: false }),
        ..Default::default()
    };
    s.complete_job(Job { read_audio: true, ..Default::default() }, report, None);
    let r_a = s.cached_at(now).controls.nav_output_route().unwrap();
    let qam_before = s.qam_route_generation;

    // Removing unrelated B while A remains current bumps QAM route generation,
    // but keeps the independent nav playback output route stable.
    report = Report {
        audio: Some(Audio { current: out_a.clone(), outputs: vec![out_a.clone()], volume: 50, muted: false }),
        ..Default::default()
    };
    s.complete_job(Job { read_audio: true, ..Default::default() }, report, None);
    assert_ne!(s.qam_route_generation, qam_before);
    assert_eq!(s.cached_at(now).controls.nav_output_route(), Some(r_a));

    // Temporarily unknown / unavailable hides the confirmed route, and returning
    // to the same A reuses A's route ID so A's failure cooldown cannot be reset.
    s.complete_job(Job { read_audio: true, ..Default::default() }, Report::default(), None);
    assert_eq!(s.cached_at(now).controls.nav_output_route(), None);
    report = Report {
        audio: Some(Audio { current: out_a.clone(), outputs: vec![out_a.clone(), out_b.clone()], volume: 50, muted: false }),
        ..Default::default()
    };
    s.complete_job(Job { read_audio: true, ..Default::default() }, report, None);
    assert_eq!(s.cached_at(now).controls.nav_output_route(), Some(r_a));

    // Switching to confirmed B assigns a distinct route ID.
    report = Report {
        audio: Some(Audio { current: out_b.clone(), outputs: vec![out_a, out_b], volume: 50, muted: false }),
        ..Default::default()
    };
    s.complete_job(Job { read_audio: true, ..Default::default() }, report, None);
    let r_b = s.cached_at(now).controls.nav_output_route().unwrap();
    assert_ne!(r_b, r_a);
}

impl Controls {
    pub(in crate::bigpicture) fn quick_connect_pending(&self) -> bool {
        self.bt_quick_in_flight
    }

    pub(in crate::bigpicture) fn quick_connect_note(&self) -> Option<&'static str> {
        self.bt_quick_issue.map(BtQuickIssue::note)
    }

    pub(in crate::bigpicture) fn quick_connect_error(&self) -> Option<RadioError> {
        self.bt_quick_issue.filter(|_| self.bt_quick_is_primary).map(BtQuickIssue::radio)
    }

    pub(crate) fn wifi_scanning(&self) -> bool { self.wifi_scanning }

    pub(crate) fn wifi_hidden_join_pending(&self) -> bool { self.wifi_hidden_join_pending }

    pub(crate) fn wifi_disconnect_ticket(&self) -> Option<u64> { self.wifi_disconnect_ticket }

    pub(crate) fn wifi_join_result(&self, ticket: u64, now: Instant) -> Option<Result<(), RadioError>> {
        self.wifi_join_reply.as_ref()
            .filter(|reply| reply.ticket == ticket && reply.fresh(now))
            .map(|reply| reply.result)
    }

    pub(crate) fn wifi_saved_retry_available(&self, ticket: u64, bssid: &str, now: Instant) -> bool {
        !self.loading && !self.unavailable && !self.wifi_busy && !self.pending_radio
            && self.radios.wifi == RadioState::On && !self.radios.ssh_active
            && self.wifi_saved_retry_matches(ticket, bssid, now)
    }

    pub(crate) fn wifi_saved_retry_matches(&self, ticket: u64, bssid: &str, now: Instant) -> bool {
        self.wifi_join_reply.as_ref().is_some_and(|reply| reply.ticket == ticket
                && reply.fresh(now) && reply.saved_retry.as_ref()
                    .is_some_and(|ap| ap.bssid.eq_ignore_ascii_case(bssid)))
    }
    /// The master slider may capture this exact output on press. Alias or
    /// unavailable publications are never a writable drag destination.
    pub(in crate::bigpicture) fn qam_audio_endpoint(&self) -> Option<&Target> {
        if self.unavailable || self.loading || self.switching {
            return None;
        }
        self.current.as_ref().map(|output| &output.target)
    }

    pub(in crate::bigpicture) fn qam_output_levels(&self) -> Option<(u16, bool)> {
        self.raw_volume.zip(self.qam_observed_output_muted)
    }

    /// Only an accepted current-route observation, never the optimistic
    /// SystemStatus volume_muted or a pending write. The visit floor also
    /// prevents publication of a pre-switch/pre-wake cached sample.
    pub(in crate::bigpicture) fn decky_output_mute(&self, now: Instant, since: Option<Instant>) -> Option<bool> {
        self.qam_audio_endpoint()?;
        if self.pending_audio || self.audio_error { return None; }
        let observed = self.decky_audio_observed_at?;
        if since.is_some_and(|floor| observed < floor)
            || now.checked_duration_since(observed)? >= Duration::from_secs(5)
        {
            return None;
        }
        self.qam_observed_output_muted
    }

    /// Parse the native active-port observation from the exact same sink
    /// inventory as the graph. Missing identity, a colliding index/name/serial
    /// or a named-port inventory without a valid active port is not proof.
    pub(in crate::bigpicture) fn settings_output_port(raw: &str,
        target: &audio_mixer::SettingsAudioTarget) -> Option<Option<String>>
    {
        use serde_json::Value;
        if raw.len()>4*1024*1024 || target.kind!=audio_mixer::SettingsAudioKind::Output
            || target.serial==0 || target.index==u32::MAX || target.name.is_empty() {return None;}
        let rows:Vec<Value>=serde_json::from_str(raw).ok()?;
        let serial=|v:&Value|v.get("properties")?.get("object.serial").and_then(|s|
            s.as_u64().or_else(||s.as_str().filter(|s| !s.is_empty() && s.bytes().all(|b|b.is_ascii_digit()))
                .and_then(|s|s.parse().ok())));
        let mut matching=rows.iter().filter(|row|
            row.get("name").and_then(Value::as_str)==Some(target.name.as_str())
                || row.get("index").and_then(Value::as_u64)==Some(u64::from(target.index))
                || serial(row)==Some(target.serial));
        let row=matching.next()?;
        if matching.next().is_some() || row.get("name").and_then(Value::as_str)!=Some(target.name.as_str())
            || row.get("index").and_then(Value::as_u64)!=Some(u64::from(target.index))
            || serial(row)!=Some(target.serial) {return None;}
        let no_ports=match row.get("ports") {
            Some(Value::Null)=>true,
            Some(Value::Array(p))=>p.is_empty(),
            Some(Value::Object(p))=>p.is_empty(),
            None=>matches!(row.get("active_port"),Some(Value::Null)),
            _=>false,
        };
        let port=match row.get("active_port") {
            None|Some(Value::Null) if no_ports=>return Some(None),
            Some(v)=>v.as_str().or_else(||v.get("name")?.as_str())?,
            _=>return None,
        };
        if port.is_empty() && no_ports {return Some(None);}
        (!port.trim().is_empty() && port.len()<=255 && !port.starts_with('-')
            && !port.chars().any(char::is_control)).then(||Some(port.to_owned()))
    }

    pub(in crate::bigpicture) fn settings_output_epoch() -> u64 {
        host::settings_output_epoch()
    }

    pub(in crate::bigpicture) fn settings_output_matches(&self,
        output:&audio_mixer::SettingsAudioNode, port:Option<&Option<String>>,
        epoch:Option<u64>, generation:Option<u64>, now:Instant) -> bool
    {
        let Some(witness)=self.settings_output.as_ref() else{return false;};
        !self.unavailable && !self.loading && !self.switching && !self.pending_audio
            && self.settings_output_lease.as_ref().is_some_and(SettingsOutputLease::live)
            && output.is_default && output.target.kind==audio_mixer::SettingsAudioKind::Output
            && port==Some(&witness.port) && epoch==Some(witness.host_epoch)
            && witness.host_epoch==Self::settings_output_epoch()
            && generation==Some(self.settings_output_generation)
            && now.checked_duration_since(witness.observed_at).is_some_and(|age|age<Duration::from_secs(6))
            && self.current.as_ref().is_some_and(|current|current.target==witness.managed)
            && witness.target==output.target
            && output.volume.map(u16::from)==self.raw_volume && output.volume.is_some()
            && output.mute==self.qam_observed_output_muted && output.mute.is_some()
    }

    /// Read only the last pinned native output already accepted by the
    /// managed worker. A plain QAM target, level, name or index is not a
    /// physical identity. This accessor never starts or refreshes a read.
    pub(in crate::bigpicture) fn mono_output_witness(&self, now: Instant) -> Option<audio_mixer::mono::PhysicalOutput> {
        let current = self.qam_audio_endpoint()?;
        let witness = self.settings_output.as_ref()?;
        if self.pending_audio || self.audio_error || current != &witness.managed
            || mono_inlet_target(current) || self.raw_volume.is_none() || self.qam_observed_output_muted.is_none()
        { return None; }
        let lease = self.settings_output_lease.as_ref()?;
        witness.mono_physical(current, lease, now)
    }

    pub(in crate::bigpicture) fn settings_output_generation(&self)->u64 {
        self.settings_output_generation
    }

    pub(in crate::bigpicture) fn settings_output_lease(&self)->Option<Arc<std::sync::atomic::AtomicBool>> {
        self.settings_output_lease.as_ref().filter(|lease|lease.live()).map(|lease|lease.0.clone())
    }
    pub(in crate::bigpicture) fn qam_switch_choices(&self, current: &Output, now: Instant)
        -> Option<(&[Output], Duration)> {
        self.qam_switch_menu.as_ref()?.live(current, host::settings_output_epoch(), now)
    }

    pub(in crate::bigpicture) fn qam_output_generation(&self) -> u64 {
        self.qam_route_generation
    }

    /// Read-only playback output route identity for navigation feedback.
    /// Stable across unrelated output inventory changes; `None` while unknown,
    /// switching, loading, or in error. Grants no write authority.
    pub(in crate::bigpicture) fn nav_output_route(&self) -> Option<u64> {
        if self.unavailable || self.loading || self.switching || self.audio_error || self.current.is_none() {
            return None;
        }
        self.nav_output_route
    }

    pub(in crate::bigpicture) fn qam_output_outcome(&self, key: &QamOutputKey) -> Option<QamOutputOutcome> {
        self.qam_output_receipt.as_ref()
            .filter(|receipt| &receipt.key == key && receipt.observed_route == self.qam_route_generation)
            .map(|receipt| receipt.outcome)
    }

    /// Preserve a still-fresh physical microphone observation through a busy
    /// frame. This is a display value, not a capability to change that source.
    pub(in crate::bigpicture) fn qam_observed_microphone_gain(&self) -> Option<u8> {
        if self.unavailable || self.loading { return None; }
        let endpoint = self.mic_endpoint.as_ref()?;
        if !mic_wire_source_matches(endpoint, self.mic_source_id.as_deref()?) { return None; }
        self.mic_volume_pct.map(|gain| gain.min(100))
    }

    /// The existing worker, not a missing gain, owns the transient read state.
    pub(in crate::bigpicture) fn qam_microphone_read_pending(&self) -> bool {
        self.qam_mic_read_pending
    }

    /// Only fresh complete source-inventory evidence may collapse the mic row.
    pub(in crate::bigpicture) fn qam_microphone_confirmed_absent(&self) -> bool {
        self.qam_mic_absent && !self.unavailable && !self.loading && !self.switching
            && !self.pending_mixer && self.mic_source_id.is_none() && self.mic_endpoint.is_none()
            && self.mic_volume_pct.is_none() && self.mic_muted.is_none()
    }

    /// Gain/mute gestures cannot adopt a default alias or stale source label.
    pub(in crate::bigpicture) fn qam_microphone_target(&self) -> Option<&Target> {
        if self.unavailable || self.loading || self.switching {
            return None;
        }
        let target = self.mic_endpoint.as_ref()?;
        mic_wire_source_matches(target, self.mic_source_id.as_deref()?).then_some(target)
    }

    /// Presentation-only join to a current, independently verified Settings
    /// graph row. Do not compare a Pulse index to a Wire node id or grant
    /// writes from this check; action admission remains separately guarded.
    pub(in crate::bigpicture) fn settings_mic_source_matches(
        &self, node: &audio_mixer::SettingsAudioNode,
    ) -> bool {
        if self.pending_mixer { return false; }
        let Some(Target::Wire { serial, name, .. }) = self.qam_microphone_target() else { return false };
        node.matches_wire_source(*serial, name)
    }

    /// Gain, mute and a physical endpoint are independent observations.
    /// Never furnish the cached default alias as a writable/readback pair.
    pub(in crate::bigpicture) fn qam_microphone_readback(
        &self,
    ) -> Option<(&Target, &str, Option<u8>, Option<bool>)> {
        Some((self.qam_microphone_target()?, self.mic_source_id.as_deref()?,
            self.mic_volume_pct, self.mic_muted))
    }

    pub(in crate::bigpicture) fn track_route_revision(&self) -> u64 {
        self.track_route_revision
    }

    pub(in crate::bigpicture) fn global_track_route_revision(&self) -> u64 {
        self.global_track_route_revision
    }

    pub(in crate::bigpicture) fn lost_tracks_since(&self, since_revision: u64) -> Vec<u32> {
        self.track_loss_revisions
            .iter()
            .filter_map(|(&id, &rev)| (rev > since_revision).then_some(id))
            .collect()
    }

    pub(in crate::bigpicture) fn qam_mixer_receipt(&self) -> Option<&QamMixerReceipt> {
        self.qam_mixer_receipt.as_ref()
    }

    /// Never infer the native QAM switch from Wi-Fi/Bluetooth or health alone.
    pub(in crate::bigpicture) fn qam_airplane_readback(&self, now: Instant) -> Option<bool> {
        if self.unavailable || self.loading { return None; }
        self.qam_explicit_airplane.filter(|(_, stamp)| stamp.fresh(now)).map(|(enabled, _)| enabled)
    }

    /// Read only the receipt issued for this exact submission. Current radio
    /// bits remain readback, not evidence that a particular write took effect.
    pub(in crate::bigpicture) fn qam_radio_result(&self, id: u64) -> Option<Result<Option<bool>, RadioError>> {
        self.qam_radio_receipt.filter(|receipt| receipt.id == id).map(|receipt| receipt.result)
    }

    /// Only a real write can retire the visible association while in flight.
    /// Passive reads and discovery must preserve an independently fresh observation.
    pub(crate) fn wifi_read_pending(&self) -> bool {
        self.wifi_change_pending || self.pending_wifi_radio
    }

    pub(super) fn bluetooth_read_pending(&self) -> bool {
        self.pending_bluetooth_radio
    }

    /// Wired evidence is independent of Wi-Fi power/pending state.
    pub(crate) fn ethernet_readback(&self) -> Option<&EthernetReadback> {
        self.ethernet_readback.as_ref()
    }

    /// The shared receipt remains usable on the root, but a Details visit
    /// must not promote an earlier sample because it happened to arrive late.
    pub(crate) fn ethernet_readback_after(&self, opened: Instant) -> Option<&EthernetReadback> {
        self.ethernet_sampled_at.filter(|at| *at > opened)?;
        self.ethernet_readback()
    }

    /// Independent, display-only IPv4 / IPv6 default-route observations.
    /// These interface names never grant an action or select a speed sample.
    pub(crate) fn default_route_interfaces(&self) -> [Option<&str>; 2] {
        self.default_route_interfaces.each_ref().map(|route| route.interface().map(String::as_str))
    }

    /// Distinguish proved absence from missing evidence independently for both
    /// the details leaf and the Internet root's gateway reconciliation.
    pub(crate) fn default_route_details(&self) -> [(Option<&str>, bool); 2] {
        self.default_route_interfaces.each_ref().map(|route| (
            route.interface().map(String::as_str), matches!(route, DefaultRoute::VerifiedAbsent),
        ))
    }

    /// This is distinct from the legacy AP picker/detail cache. A current
    /// connected receipt and non-busy controls are required for publication.
    pub(crate) fn wifi_network_details(&self) -> Option<&WifiNetworkDetails> {
        self.wifi_network_details.as_ref()
    }

    /// Opaque read-only evidence for this exact AP, never a disconnect ticket.
    pub(crate) fn connected_details_association(&self, bssid: &str) -> Option<u64> {
        if self.unavailable || self.pending_radio || self.wifi_busy || self.wifi_read_pending()
            || !self.wifi_scan_device_ready
        {
            return None;
        }
        self.connected_details_association.as_ref().filter(|(peer, _)| peer.eq_ignore_ascii_case(bssid))
            .map(|(_, epoch)| *epoch)
    }

    /// AP, address families and proxy are one fresh publication, not joined by SSID.
    pub(crate) fn scoped_wifi_readback(&self) -> Option<&ScopedWifiReadback> {
        self.scoped_wifi_readback.as_ref().map(|(group, _)| group)
    }

    /// The page's visit floor further restricts the already admitted group.
    /// This is the start of the worker observation, not receipt delivery.
    pub(crate) fn scoped_wifi_readback_after(&self, opened: Instant) -> Option<&ScopedWifiReadback> {
        ScopedWifiReadback::for_visit(self.scoped_wifi_readback.as_ref(), opened)
    }

    /// Only a confirmed idle radio can be toggled; queue_radio and its
    /// worker independently recheck SSH, pending state and readback.
    pub(crate) fn wifi_toggle_target(&self) -> Option<bool> {
        if self.unavailable || self.loading || self.pending_radio || self.wifi_busy {
            return None;
        }
        match self.radios.wifi {
            RadioState::On if !self.radios.ssh_active => Some(false),
            RadioState::Off => Some(true),
            _ => None,
        }
    }
}

#[cfg(test)]
mod w52_net_join_owner_tests {
    use super::*;

    const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";
    const PEER: &str = "02:00:00:00:00:13";

    fn state(now: Instant) -> State {
        let mut state = State::default();
        state.report.radios = Some(Radios { wifi: RadioState::On, ..Radios::default() });
        state.radio_observation = Some(NetworkObservation { generation: 1, at: now });
        state.report.health.wifi = Wifi::Connected;
        state.wifi_observation = Some(NetworkObservation { generation: 1, at: now });
        state.report.wifi = Some(WifiSnapshot {
            detail: Some(WifiConnectionDetail { device: "wlan-fixture".into(), ..Default::default() }),
            ..Default::default()
        });
        state
    }

    #[test]
    fn w52_hidden_join_reports_only_queue_admission_and_its_terminal_ticket() {
        let now = Instant::now();
        let mut state = state(now);
        let join = |state: &mut State| state.admit_hidden_wifi("fixture".into(), None, WifiSecurity::Open);
        state.queued.wifi = Some(WifiRequest::Scan);
        assert_eq!(join(&mut state), Err("Another Wi-Fi change is pending."));
        assert!(state.cached_at(now).controls.wifi_scanning());
        assert!(!state.cached_at(now).controls.wifi_hidden_join_pending());
        assert!(state.queued.wifi_join_ticket.is_none());

        state.report.radios.as_mut().unwrap().ssh_active = true;
        state.queued.wifi = None;
        assert_eq!(join(&mut state), Err("Blocked while an SSH session is active"));
        assert!(state.queued.wifi.is_none());

        state.report.radios.as_mut().unwrap().ssh_active = false;
        let ticket = join(&mut state).unwrap();
        assert!(state.cached_at(now).controls.wifi_hidden_join_pending());
        assert!(!state.cached_at(now).controls.wifi_scanning());
        assert!(join(&mut state).is_err());
        let (job, _, _) = state.next_slow();
        assert_eq!(job.wifi_join_ticket, Some(ticket));
        state.complete(Report {
            network_generation: job.network_generation,
            wifi_join_reply: Some(WifiJoinReply { ticket, at: now,
                result: Err(RadioError::Unconfirmed), saved_retry: None }),
            ..Report::default()
        });
        let controls = state.cached_at(now).controls;
        assert!(!controls.wifi_hidden_join_pending());
        assert_eq!(controls.wifi_join_result(ticket, now), Some(Err(RadioError::Unconfirmed)));
        assert_eq!(controls.wifi_join_result(ticket.wrapping_add(1), now), None);
        assert_eq!(controls.wifi_join_result(ticket, now + WIFI_JOIN_RESULT_VALID), None);
    }

    #[test]
    fn w52_controls_equality_distinguishes_private_join_receipt_and_retry_identity() {
        let now = Instant::now();
        let initial = Controls {
            wifi_join_reply: Some(WifiJoinReply {
                ticket: 7,
                at: now,
                result: Err(RadioError::Unconfirmed),
                saved_retry: Some(WifiAp {
                    device: WifiScanDevice {
                        name: "wlan-fixture".into(),
                        object: "/fixture/device/4".into(),
                    },
                    bssid: PEER.into(),
                    ssid: "fixture".into(),
                    security: WifiSecurity::Wpa2,
                    saved_uuid: Some(UUID.into()),
                }),
            }),
            ..Controls::default()
        };
        // Compare the real projected Controls without emitting private identifiers.
        assert!(initial == initial.clone());
        let check = |change: fn(&mut WifiJoinReply)| {
            let mut altered = initial.clone();
            change(altered.wifi_join_reply.as_mut().unwrap());
            assert!(initial != altered);
        };
        check(|r| r.ticket += 1);
        check(|r| r.at = r.at + Duration::from_millis(1));
        check(|r| r.result = Ok(()));
        check(|r| r.saved_retry = None);
        check(|r| r.saved_retry.as_mut().unwrap().device.name = "wlan-other".into());
        check(|r| r.saved_retry.as_mut().unwrap().device.object = "/fixture/device/5".into());
        check(|r| r.saved_retry.as_mut().unwrap().bssid = "02:00:00:00:00:14".into());
        check(|r| r.saved_retry.as_mut().unwrap().ssid = "other-fixture".into());
        check(|r| r.saved_retry.as_mut().unwrap().security = WifiSecurity::Wpa3);
        check(|r| r.saved_retry.as_mut().unwrap().saved_uuid = None);
        check(|r| r.saved_retry.as_mut().unwrap().saved_uuid =
            Some("550e8400-e29b-41d4-a716-446655440001".into()));
        let mut retired = initial.clone();
        retired.wifi_join_reply = None;
        assert!(initial != retired);
    }

    #[test]
    fn w52_saved_ap_retry_cannot_migrate_to_same_name_or_revive_after_removal() {
        let now = Instant::now();
        let mut s = state(now);
        let device = WifiScanDevice { name: "wlan-fixture".into(), object: "/fixture/device/4".into() };
        let ap = WifiAp { device: device.clone(), bssid: PEER.into(), ssid: "fixture".into(),
            security: WifiSecurity::Wpa2, saved_uuid: Some(UUID.into()) };
        let saved = WifiSnapshot {
            scan_device: Some(device),
            networks: vec![WifiNetwork { bssid: PEER.into(), ssid: "fixture".into(), signal: None,
                band: Default::default(), security: WifiSecurity::Wpa2, in_use: false, saved: true,
                saved_uuid: Some(UUID.into()) }],
            saved: vec![SavedWifiNetwork { name: "fixture".into(), uuid: UUID.into(), active: false }],
            ..WifiSnapshot::default()
        };
        s.report.wifi = Some(saved.clone());
        s.report.wifi_join_reply = Some(WifiJoinReply { ticket: 7, at: now,
            result: Err(RadioError::Unconfirmed), saved_retry: Some(ap.clone()) });
        assert!(s.saved_retry_matches(7, &ap, now));
        assert!(!s.saved_retry_matches(8, &ap, now));
        assert!(!s.saved_retry_matches(7, &ap, now + Duration::from_secs(120)));
        let mut replacement = saved.clone();
        replacement.networks[0].bssid = "02:00:00:00:00:14".into();
        let job = Job { read_wifi: true, ..Job::default() };
        s.complete_job(job.clone(), Report { wifi: Some(replacement), ..Report::default() }, None);
        assert!(!s.saved_retry_matches(7, &ap, now));
        s.complete_job(job, Report { wifi: Some(saved), ..Report::default() }, None);
        assert!(!s.saved_retry_matches(7, &ap, now));
    }

    #[test]
    fn w52_disconnect_ticket_retires_changed_expired_or_protected_associations() {
        let now = Instant::now();
        let mut s = state(now);
        let target = WifiDisconnectTarget {
            owner: ":1.12".into(),
            link: super::super::net_diag::WifiLinkIdentity {
                device: "wlan-fixture".into(), device_path: "/fixture/device/4".into(),
                activation_path: "/fixture/activation/3".into(),
            },
            ap: "/fixture/ap/1".into(),
            read_only_peer: None,
        };
        let sample = |generation| NetworkObservation { generation, at: now };
        s.update_wifi_disconnect_lease(Some((target.clone(), sample(1))), now);
        let initial = s.current_wifi_disconnect(now).unwrap().id;
        s.update_wifi_disconnect_lease(Some((target.clone(), sample(2))), now);
        assert_eq!(s.current_wifi_disconnect(now).unwrap().id, initial);

        let new_target = WifiDisconnectTarget { ap: "/fixture/ap/2".into(), ..target };
        s.update_wifi_disconnect_lease(Some((new_target, sample(3))), now);
        let second = s.current_wifi_disconnect(now).unwrap().id;
        assert_ne!(second, initial);
        assert!(!s.admit_wifi_disconnect(initial, now));
        assert!(!s.admit_wifi_disconnect(second, now + WIFI_DETAIL_VALID));

        s.report.radios.as_mut().unwrap().ssh_active = true;
        assert!(!s.admit_wifi_disconnect(second, now));
        s.report.radios.as_mut().unwrap().ssh_active = false;
        assert!(s.admit_wifi_disconnect(second, now));
        assert!(!s.admit_wifi_disconnect(second, now));
        assert!(matches!(s.queued.wifi, Some(WifiRequest::DisconnectAssociation(_))));
    }
}

#[test]
fn w07_wifi_toggle_requires_confirmed_idle_radio_and_preserves_ssh() {
    let mut c = Controls::default();
    assert_eq!(c.wifi_toggle_target(), None);
    c.radios.wifi = RadioState::On;
    assert_eq!(c.wifi_toggle_target(), Some(false));
    c.radios.ssh_active = true;
    assert_eq!(c.wifi_toggle_target(), None);
    c.radios.wifi = RadioState::Off;
    assert_eq!(c.wifi_toggle_target(), Some(true));
    c.pending_radio = true;
    assert_eq!(c.wifi_toggle_target(), None);
    c.pending_radio = false;
    c.wifi_busy = true;
    assert_eq!(c.wifi_toggle_target(), None);
    c.wifi_busy = false;
    c.unavailable = true;
    assert_eq!(c.wifi_toggle_target(), None);
    c.unavailable = false;
    c.loading = true;
    assert_eq!(c.wifi_toggle_target(), None);
    c.loading = false;
    c.radios.wifi = RadioState::Unavailable;
    assert_eq!(c.wifi_toggle_target(), None);
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct MixerSnapshot {
    pub streams: Vec<AppAudioStream>,
    pub stream_backend: Option<StreamBackend>,
    pub mic_source_id: Option<String>,
    pub mic_volume_pct: Option<u8>,
    pub mic_muted: Option<bool>,
    pub mic_target: Option<Target>,
    /// Complete successful raw source inventory plus no independent positive source evidence.
    pub observed_no_mic_source: bool,
    pub bt_audio_cards: Vec<BluetoothAudioCardInfo>,
}

impl MixerSnapshot {
    fn verified_mic_target(&self) -> Option<&Target> {
        let target = self.mic_target.as_ref()?;
        mic_wire_source_matches(target, self.mic_source_id.as_deref()?).then_some(target)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct WifiSnapshot {
    pub networks: Vec<WifiNetwork>,
    pub saved: Vec<SavedWifiNetwork>,
    pub detail: Option<WifiConnectionDetail>,
    pub scoped_details: Option<(WifiNetworkDetails, Instant)>,
    pub scan_device: Option<WifiScanDevice>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WifiScanDevice {
    pub name: String,
    pub object: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WifiAp {
    device: WifiScanDevice,
    bssid: String,
    ssid: String,
    security: WifiSecurity,
    saved_uuid: Option<String>,
}

fn selectable_bssid(bssid: &str) -> bool {
    super::bluez_manager::is_valid_mac(bssid)
        && bssid != "00:00:00:00:00:00"
        && u8::from_str_radix(&bssid[..2], 16).is_ok_and(|byte| byte & 1 == 0)
}

impl WifiSnapshot {
    fn exact_ap(&self, bssid: &str) -> Option<&WifiNetwork> {
        if !selectable_bssid(bssid) { return None; }
        let mut rows = self.networks.iter().filter(|row| row.bssid.eq_ignore_ascii_case(bssid));
        let row = rows.next()?;
        rows.next().is_none().then_some(row)
    }

    fn same_scan(&self, other: &Self) -> bool {
        self.scan_device == other.scan_device
            && self.networks.len() == other.networks.len()
            && self.networks.iter().all(|left| other.exact_ap(&left.bssid).is_some_and(|r|
                left.ssid == r.ssid && left.security == r.security && left.saved_uuid == r.saved_uuid))
    }
}

impl WifiAp {
    fn matches(&self, scan: &WifiSnapshot) -> Option<bool> {
        if scan.scan_device.as_ref() != Some(&self.device) { return None; }
        let live = scan.exact_ap(&self.bssid)?;
        if live.ssid != self.ssid || live.security != self.security { return None; }
        Some(live.in_use)
    }

    fn saved_retry_matches(&self, scan: &WifiSnapshot) -> bool {
        self.security.requires_password() && self.matches(scan) == Some(false)
            && self.saved_uuid.as_ref().is_some_and(|uuid| is_valid_nmcli_uuid(uuid)
                && scan.exact_ap(&self.bssid).and_then(|row| row.saved_uuid.as_ref()) == Some(uuid)
                && scan.saved.iter().filter(|profile| profile.uuid.eq_ignore_ascii_case(uuid)).count() == 1)
    }

    fn readback_confirmed(&self, scan: &WifiSnapshot) -> bool {
        self.matches(scan) == Some(true)
            && scan.detail.as_ref().is_some_and(|detail| detail.device == self.device.name)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct WifiJoinReply {
    ticket: u64,
    at: Instant,
    result: Result<(), RadioError>,
    saved_retry: Option<WifiAp>,
}

impl WifiJoinReply {
    fn fresh(&self, now: Instant) -> bool {
        let ttl = if self.saved_retry.is_some() { Duration::from_secs(120) }
            else { WIFI_JOIN_RESULT_VALID };
        now.checked_duration_since(self.at).is_some_and(|age| age < ttl)
    }
}

// The command owner retains these objects. Settings sees only a short-lived,
// equality-only gesture number and cannot substitute a name or an interface.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct WifiDisconnectTarget {
    owner: String,
    link: super::net_diag::WifiLinkIdentity,
    ap: String,
    // Exact AP address from the existing owner-bound station observation.
    // Not needed by, and does not participate in, a write capability.
    read_only_peer: Option<String>,
}

impl WifiDisconnectTarget {
    fn same_write_target(&self, other: &Self) -> bool {
        self.owner == other.owner && self.link == other.link && self.ap == other.ap
    }
}

#[derive(Clone)]
pub(crate) struct WifiDisconnectLease {
    target: WifiDisconnectTarget,
    id: u64,
    details_epoch: Option<u64>,
    observed: NetworkObservation,
}

impl WifiDisconnectLease {
    fn fresh(&self, now: Instant) -> bool {
        now.checked_duration_since(self.observed.at).is_some_and(|age| age < WIFI_DETAIL_VALID)
    }
}

#[derive(Clone)]
pub(crate) enum WifiRequest {
    Scan,
    Connect {
        ssid: String,
        psk: Option<String>,
        security: WifiSecurity,
        hidden: bool,
    },
    ConnectAp {
        ap: WifiAp,
        psk: Option<String>,
        manual_retry: bool,
    },
    ReconnectSaved {
        uuid: String,
    },
    ForgetSaved {
        uuid: String,
    },
    DisconnectAssociation(WifiDisconnectLease),
    // Only a pending/protection fixture. There is no unspecific production write.
    #[cfg(test)]
    DisconnectActive,
}

impl WifiRequest {
    fn changes_association(&self) -> bool {
        !matches!(self, Self::Scan)
    }
}

#[derive(Clone, Debug)]
enum MixerRequest {
    QamStreamVolume {
        intent: Intent,
        max_safe_volume_pct: u8,
    },
    MicMute {
        target: Target,
        muted: bool,
    },
    MicGain {
        target: Target,
        volume_pct: u8,
    },
    DefaultSource {
        source_id: String,
    },
    SetCardProfile {
        card_name: String,
        profile_name: String,
    },
}

#[derive(Clone, Debug)]
enum Request {
    Levels { target: Target, volume: Option<u8>, mute: bool },
    Unmute { target: Target, seen: u16 },
    Switch { from: Target, to: Target },
    QamOutput { ticket: QamOutputTicket, action: Box<Request> },
    SpeakerFallback { from: Target, to: Target, ceiling: u8 },
    // Unlike an explicit slider value this request may only reduce the live level.
    LimitSpeaker { target: Target, ceiling: u8, mute: bool },
}

#[derive(Clone, Default)]
struct Job {
    audio: Option<Request>,
    // Only the legacy automatic cap/mute fallback carries this revocable
    // lease. Explicit mixer, volume, mute and route actions are independent.
    audio_hotplug_lease: Option<(Arc<std::sync::atomic::AtomicBool>, Instant)>,
    light: Option<(Backlight, u8)>,
    light_seen_raw: Option<u32>,
    adaptive_light: Option<adaptive::WriteTicket>,
    radio: Option<RadioRequest>,
    qam_radio_id: Option<u64>,
    mixer: Option<MixerRequest>,
    qam_mixer_ticket: Option<QamMixerTicket>,
    // Separate from the drawer and master-output lease: only per-app work.
    track_route_lease: Option<Arc<std::sync::atomic::AtomicBool>>,
    mixer_visit: Option<(AudioScope, Arc<std::sync::atomic::AtomicBool>)>,
    mixer_probe_targets: Vec<MixerProbeTarget>,
    wifi: Option<WifiRequest>,
    wifi_join_ticket: Option<u64>,
    read_levels: bool,
    read_audio: bool,
    read_settings_output: bool,
    read_mono_output: Option<MonoRead>,
    qam_pulse_invocation: Option<u64>,
    read_radios: bool,
    read_mixer: bool,
    // Scheduling hint only, never an additional read or authorization.
    read_settings_mixer: bool,
    read_wifi: bool,
    read_ethernet: bool,
    read_default_interfaces: bool,
    read_ambient: Option<u64>,
    ambient_permit: Option<adaptive::ReadPermit>,
    require_muted: bool,
    audio_queued_at: Option<Instant>,
    light_queued_at: Option<Instant>,
    radio_queued_at: Option<Instant>,
    mixer_queued_at: Option<Instant>,
    wifi_queued_at: Option<Instant>,
    read_sysfs: bool,
    // Normal native production has distinct read-only battery/BT/Wi-Fi
    // workers. This flag suppresses the old combined health read, not light.
    independent_health: bool,
    read_clock: bool,
    queued_at: Option<Instant>,
    network_generation: u64,
}

impl Job {
    fn hotplug_live(&self) -> bool {
        self.audio_hotplug_lease.as_ref().is_none_or(|(lease, observed)| {
            lease.load(Ordering::Acquire) && audio_mixer::mono::mixer_read_current(*observed)
        })
    }

    fn changes_output_route(&self) -> bool {
        match &self.audio {
            Some(Request::Switch { .. } | Request::SpeakerFallback { .. }) => true,
            Some(Request::QamOutput { ticket, .. }) => ticket.key.from != ticket.key.to,
            _ => false,
        }
    }

    fn changes_card_route(&self) -> bool {
        matches!(self.mixer, Some(MixerRequest::SetCardProfile { .. }))
    }

    fn track_route_live(&self, ticket: &QamMixerTicket) -> bool {
        !matches!(ticket.receipt.endpoint, QamMixerEndpoint::Track { .. })
            || (self.track_route_lease.as_ref().is_some_and(|lease| lease.load(Ordering::Acquire))
                && !self.changes_output_route()
                && audio_mixer::mono::mixer_read_current(ticket.sample))
    }

    fn bind_mixer_visit(
        &mut self,
        owner: Option<&(AudioScope, Arc<std::sync::atomic::AtomicBool>)>,
        probe_targets: Option<&(AudioScope, Arc<std::sync::atomic::AtomicBool>, Vec<MixerProbeTarget>)>,
    ) {
        // A closed drawer can leave a revoked lease in the shared state.
        // Ordinary Settings / microphone refreshes must still publish then.
        if self.read_mixer && self.mixer.is_none() {
            let active_targets = probe_targets.and_then(|(probe_scope, probe_lease, targets)| {
                (!targets.is_empty()
                    && probe_lease.load(Ordering::Acquire)
                    && owner.is_some_and(|(scope, lease)| {
                        *scope == *probe_scope && Arc::ptr_eq(lease, probe_lease)
                    }))
                .then(|| targets.clone())
            });
            let want_visit = owner.is_some_and(|(scope, lease)| {
                lease.load(Ordering::Acquire)
                    && (scope.playing.is_some() || active_targets.is_some())
            });
            if want_visit {
                self.mixer_visit = owner.cloned();
                self.mixer_probe_targets = active_targets.unwrap_or_default();
            } else {
                self.mixer_visit = None;
                self.mixer_probe_targets.clear();
            }
        }
    }

    fn mixer_priority(&self) -> Option<PulsePriority> {
        if let Some(ticket) = &self.qam_mixer_ticket {
            let QamMixerEndpoint::Track { id, original, .. } = &ticket.receipt.endpoint else { return None };
            if !ticket.lease.load(Ordering::Acquire) || !self.track_route_live(ticket) {
                return None;
            }
            if let Some(MixerRequest::QamStreamVolume { intent, .. }) = &self.mixer
                && let Some(priority) = intent.write_publication_priority()
            {
                return Some(priority);
            }
            return Some(PulsePriority::Confirm { index: id.parse().ok()?, original: *original });
        }
        let (scope, visit) = self.mixer_visit.as_ref()?;
        if !visit.load(Ordering::Acquire) {
            return None;
        }
        if !self.mixer_probe_targets.is_empty() {
            return Some(PulsePriority::MixerVisible {
                scope: *scope,
                targets: self.mixer_probe_targets.clone(),
            });
        }
        scope.playing.is_some().then_some(PulsePriority::Playing(*scope))
    }

    fn passive_read(&self) -> bool {
        self.audio.is_none() && self.light.is_none() && self.radio.is_none()
            && self.mixer.is_none() && self.wifi.is_none()
    }

    fn empty(&self) -> bool {
        !self.read_clock
            && !self.read_levels
            && !self.read_audio
            && !self.read_settings_output
            && self.read_mono_output.is_none()
            && !self.read_sysfs
            && !self.read_radios
            && !self.read_mixer
            && !self.read_wifi
            && !self.read_ethernet
            && !self.read_default_interfaces
            && self.read_ambient.is_none()
            && self.audio.is_none()
            && self.light.is_none()
            && self.radio.is_none()
            && self.mixer.is_none()
            && self.wifi.is_none()
    }

    fn levels(&mut self, target: &Target, volume: Option<u8>, mute: bool) {
        if let Some((lease, _)) = self.audio_hotplug_lease.take() {
            // A new explicit level gesture cannot inherit a previous automatic mute.
            lease.store(false, Ordering::Release);
            self.audio = None;
        }
        if let Some(Request::Levels { target: old, volume: v, mute: m }) = &mut self.audio
            && old == target
        {
            *v = volume.or(*v);
            *m |= mute;
        } else {
            self.audio = Some(Request::Levels { target: target.clone(), volume, mute });
        }
    }
}

trait Backend {
    fn begin(&mut self, _deadline: Instant) {}
    fn audio(&mut self) -> Option<Audio>;
    fn mono_output_read(&mut self) -> Option<(Target, SettingsOutputWitness)> { None }
    fn settings_audio_read(&mut self) -> (Option<Audio>,Option<SettingsOutputWitness>) {
        (self.audio(),None)
    }
    fn qam_pulse_read(&mut self) -> (Option<Audio>, Option<QamPulseRoute>) {
        (self.audio(), None)
    }
    fn commit_qam_pulse_switch(
        &mut self, _switch: &QamPulseSwitch, _allowed: &dyn Fn() -> bool,
    ) -> (Option<Audio>, bool) {
        (self.audio(), false)
    }
    fn set_volume(&mut self, target: &Target, value: u8) -> bool;
    fn set_mute(&mut self, target: &Target, value: bool) -> bool;
    fn select(&mut self, target: &Target) -> bool;
    fn light(&mut self) -> Option<Light>;
    fn ambient_lux(&mut self, _valid: &dyn Fn() -> bool) -> Result<ambient_light::Sample, AmbientIssue> {
        Err(AmbientIssue::NoSensor)
    }
    fn set_light(&mut self, light: &Backlight, raw: u32) -> bool;
    fn adaptive_panel(&mut self)->Option<adaptive::Panel>{None}
    fn set_adaptive_light(&mut self,_ticket:&adaptive::WriteTicket,_valid:&dyn Fn()->bool)->bool{false}
    fn telemetry(&mut self) -> Health;
    fn radios(&mut self) -> Radios {
        Radios::default()
    }
    fn set_radio(&mut self, _request: RadioRequest) -> bool {
        false
    }
    fn invalidate_radio_cache(&mut self) {}
    fn retry_bluetooth_power_on(&mut self) -> bool {
        false
    }
    fn sleep_settle(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn mixer_snapshot(&mut self) -> MixerSnapshot {
        MixerSnapshot::default()
    }
    fn mixer_snapshot_for(&mut self, _priority: Option<PulsePriority>) -> MixerSnapshot {
        self.mixer_snapshot()
    }
    fn set_qam_stream_volume(
        &mut self,
        _intent: &Intent,
        _max_safe_volume_pct: u8,
        _fresh: &dyn Fn() -> bool,
    ) -> bool {
        false
    }
    fn set_mic_mute(&mut self, _target: &Target, _muted: bool, _fresh: &dyn Fn() -> bool) -> bool {
        false
    }
    fn set_mic_gain(&mut self, _target: &Target, _volume_pct: u8, _fresh: &dyn Fn() -> bool) -> bool {
        false
    }
    fn set_default_source(&mut self, _source_id: &str) -> bool {
        false
    }
    fn set_bt_card_profile(&mut self, _card_name: &str, _profile_name: &str) -> bool {
        false
    }
    fn wifi_snapshot(&mut self, _rescan: bool) -> WifiSnapshot {
        WifiSnapshot::default()
    }
    fn ethernet_readback(&mut self) -> Option<EthernetReadback> {
        None
    }
    fn default_route_interfaces(&mut self) -> [DefaultRoute<String>; 2] {
        Default::default()
    }
    fn wifi_snapshot_with_details(&mut self) -> (
        WifiSnapshot, Option<(ScopedWifiReadback, Instant)>, Option<WifiDisconnectTarget>,
    ) {
        (self.wifi_snapshot(false), None, None)
    }
    fn wifi_connect(
        &mut self,
        _ssid: &str,
        _psk: Option<&str>,
        _security: WifiSecurity,
        _hidden: bool,
    ) -> Result<(), &'static str> {
        Err("Wi-Fi backend unavailable")
    }
    fn wifi_connect_ap(
        &mut self, _ap: &WifiAp, _psk: Option<&str>, _fresh: &dyn Fn() -> bool,
    ) -> Result<(), &'static str> {
        Err("Wi-Fi backend unavailable")
    }
    fn wifi_reconnect_saved(&mut self, _uuid: &str) -> Result<(), &'static str> {
        Err("Wi-Fi backend unavailable")
    }
    fn wifi_forget_saved(&mut self, _uuid: &str) -> Result<(), &'static str> {
        Err("Wi-Fi backend unavailable")
    }
    fn wifi_disconnect_exact(
        &mut self, _target: &WifiDisconnectTarget, _fresh: &dyn Fn() -> bool,
    ) -> Result<(), RadioError> {
        Err(RadioError::Unavailable)
    }
    #[cfg(test)]
    fn wifi_disconnect(&mut self, _device: &str) -> Result<(), &'static str> {
        Err("Wi-Fi backend unavailable")
    }
}

#[derive(Default)]
struct Report {
    audio: Option<Audio>,
    audio_route_sampled_at: Option<Instant>,
    mono_output: Option<(Target, SettingsOutputWitness)>,
    settings_output: Option<SettingsOutputWitness>,
    qam_pulse: Option<QamPulseRoute>,
    light: Option<Light>,
    radios: Option<Radios>,
    mixer: Option<MixerSnapshot>,
    wifi: Option<WifiSnapshot>,
    wifi_route_details: Option<(ScopedWifiReadback, NetworkObservation)>,
    wifi_disconnect_target: Option<(WifiDisconnectTarget, NetworkObservation)>,
    // Capture attempt also retires stale evidence on provider failure.
    ethernet_readback: Option<(Option<EthernetReadback>, NetworkObservation)>,
    default_route_interfaces: Option<([DefaultRoute<String>; 2], NetworkObservation)>,
    ambient: Option<(u64, Instant, Result<ambient_light::Sample, AmbientIssue>)>,
    adaptive_panel: Option<adaptive::Panel>,
    // Worker completion of an attempted Wi-Fi read; scheduling throttle,
    // never authority for the scoped detail payload's own timestamp.
    wifi_read_finished: Option<Instant>,
    wifi_status: Option<String>,
    wifi_join_reply: Option<WifiJoinReply>,
    health: Health,
    network_generation: u64,
    radio_sampled_at: Option<Instant>,
    health_sampled_at: Option<Instant>,
    clock: Option<(u64, String)>,
    clock_read_at: Option<Instant>,
    clock_wake: Option<u64>,
    clock_window: Option<(u64, u64)>,
    mixer_error: Option<bool>,
    mixer_sampled_at: Option<Instant>,
    qam_mixer_receipt: Option<QamMixerReceipt>,
    audio_error: bool,
    light_error: bool,
    radio_error: RadioError,
    // Exact command result, unaffected by a subsequent association or sample.
    qam_radio_result: Option<(u64, Result<bool, RadioError>)>,
}

impl Request {
    fn valid_for(&self, audio: &Audio, require_muted: bool) -> bool {
        // An intermediate node is never physical read/write authority.
        if mono_inlet_target(&audio.current.target) { return false; }
        match self {
            Self::LimitSpeaker { target, .. } => audio.current.target == *target
                && output_to_mixer_device(&audio.current, audio.volume, audio.muted)
                    .is_some_and(|dev| dev.device_kind == AudioDeviceKind::BuiltInSpeakers),
            Self::Switch { from, to } | Self::SpeakerFallback { from, to, .. } => {
                audio.current.target == *from && !mono_inlet_target(to)
                    && audio.outputs.iter().any(|o| o.target == *to)
            }
            Self::QamOutput { ticket, action } => ticket.key.from.target == audio.current.target
                && ticket.before.is_none_or(|before| before == (audio.volume, audio.muted))
                && (ticket.key.from == ticket.key.to
                    || (audio.outputs.iter().filter(|o| o.target == ticket.key.from.target).count() == 1
                        && audio.outputs.iter().filter(|o| o.target == ticket.key.to.target).count() == 1))
                && action.valid_for(audio, require_muted),
            Self::Unmute { target, seen } => audio.current.target == *target && audio.muted && audio.volume == *seen,
            Self::Levels { target, mute, .. } => audio.current.target == *target && (!require_muted || *mute || audio.muted),
        }
    }
}

/// Harden audio snapshots across external display/dock hotplug transitions:
/// deduplicate aliased targets and reject inconsistent reads where `current`
/// is missing from a non-empty available output list so stale writes are
/// revoked and a bounded fast recovery read restores a valid sink.
fn reconcile_audio_snapshot(audio: Option<Audio>) -> Option<Audio> {
    let mut audio = audio?;
    if mono_inlet_target(&audio.current.target) { return None; }
    if !audio.outputs.is_empty() {
        let mut deduped = Vec::with_capacity(audio.outputs.len());
        for output in audio.outputs {
            if !mono_inlet_target(&output.target) && !deduped.iter().any(|seen: &Output| seen.target == output.target) {
                deduped.push(output);
            }
        }
        if !deduped.iter().any(|o| o.target == audio.current.target) {
            return None;
        }
        audio.outputs = deduped;
    }
    Some(audio)
}

fn mono_inlet_target(target: &Target) -> bool {
    let name = match target {
        Target::Pulse { name, .. } | Target::PulsePort { name, .. } | Target::Wire { name, .. } => name,
    };
    audio_mixer::mono::auxiliary_inlet(Some(name))
}

fn is_preferred_internal_audio(output: &Output) -> bool {
    if mono_inlet_target(&output.target) { return false; }
    let text = match &output.target {
        Target::Pulse { name, .. } => format!("{name} {}", output.label),
        Target::PulsePort { name, port, .. } => format!("{name} {port} {}", output.label),
        Target::Wire { name, .. } => format!("{name} {}", output.label),
    }
    .to_ascii_lowercase();
    let external = text.contains("hdmi")
        || text.contains("displayport")
        || text.contains("dock")
        || text.contains("usb")
        || text.contains("bluez")
        || text.contains("bluetooth")
        || text.contains("headphone")
        || text.contains("headset");
    !external
        && (text.contains("speaker")
            || text.contains("internal")
            || text.contains("built-in")
            || text.contains("builtin")
            || text.contains("analog"))
}

/// Choose a valid surviving audio output when `unplugged` disappears.
/// Prefers an internal/built-in output if multiple remain, never returns the
/// unplugged target, and returns `None` cleanly if no output remains.
pub(crate) fn select_fallback_audio_output<'a>(
    unplugged: &Target,
    outputs: &'a [Output],
) -> Option<&'a Output> {
    let mut first_valid: Option<&'a Output> = None;
    for output in outputs {
        if output.target == *unplugged || mono_inlet_target(&output.target) {
            continue;
        }
        if is_preferred_internal_audio(output) {
            return Some(output);
        }
        first_valid.get_or_insert(output);
    }
    first_valid
}

/// Snapshot of a display output observed during external monitor hotplug.
#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DisplayOutput {
    pub name: String,
    pub connected: bool,
    pub internal: bool,
}

/// User Auto-HDR and dock graphics configuration that external display hotplug
/// transitions must preserve read-only without mutating or resetting.
#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DockGraphicsConfig {
    pub auto_hdr: bool,
    pub hdr_output_enabled: bool,
    pub dock_resolution: Option<(u32, u32)>,
    pub dock_refresh_mhz: Option<u32>,
}

/// Resolve the active display output after an external monitor hotplug event
/// without crashing on empty lists or mutating user Auto-HDR / dock graphics
/// settings.
#[cfg(test)]
pub(crate) fn resolve_display_hotplug<'a>(
    current: Option<&str>,
    outputs: &'a [DisplayOutput],
    _user_config: &DockGraphicsConfig,
) -> Option<&'a DisplayOutput> {
    let valid = |o: &&DisplayOutput| o.connected && !o.name.trim().is_empty();
    if let Some(cur) = current
        && let Some(kept) = outputs.iter().find(|o| valid(o) && o.name == cur)
    {
        return Some(kept);
    }
    outputs
        .iter()
        .find(|o| valid(o) && o.internal)
        .or_else(|| outputs.iter().find(|o| valid(o)))
}

fn adjust_audio<B: Backend>(
    backend: &mut B,
    request: &Request,
    require_muted: bool,
    allowed: &dyn Fn() -> bool,
) -> (Option<Audio>, bool) {
    // Backends without a verified standby read must not guess its level.
    adjust_audio_with_standby(backend, request, require_muted, allowed, |_, _| None)
}

fn adjust_audio_with_standby<B: Backend>(
    backend: &mut B,
    request: &Request,
    require_muted: bool,
    allowed: &dyn Fn() -> bool,
    read_standby: impl Fn(&mut B, &Target) -> Option<(u16, bool)>,
) -> (Option<Audio>, bool) {
    if let Request::QamOutput { ticket, .. } = request
        && let Some(switch) = ticket.pulse_switch.as_ref()
    {
        return backend.commit_qam_pulse_switch(switch, allowed);
    }
    let Some(before) = backend.audio() else { return (None, false) };
    if !allowed() || !request.valid_for(&before, require_muted) {
        return (Some(before), false);
    }
    // The outer scoped request compares the displayed endpoint AND levels
    // before the write; the inner actuator reuses the existing verified readback.
    let request = match request {
        Request::QamOutput { action, .. } => action.as_ref(),
        ordinary => ordinary,
    };
    match request {
        Request::QamOutput { .. } => (Some(before), false),
        Request::SpeakerFallback { to, ceiling, .. } => {
            // Never expose a boosted standby sink and then try to fix it after
            // the speaker is audible. Failure to establish identity/levels is
            // not permission to select it. Never issue an unmute here.
            let Some((level, muted)) = read_standby(backend, to) else { return (Some(before), false) };
            let safe = audio_mixer::hotplug_volume(level, *ceiling);
            if level > u16::from(safe) && (!allowed() || !backend.set_volume(to, safe)) {
                return (backend.audio(), false);
            }
            let Some(live) = backend.audio() else { return (None, false) };
            if !request.valid_for(&live, false) || !allowed()
                || !read_standby(backend, to).is_some_and(|(v, m)| v <= u16::from(safe) && m == muted) {
                return (Some(live), false);
            }
            let sent = allowed() && backend.select(to);
            let after = backend.audio();
            let ok = sent && after.as_ref().is_some_and(|a| &a.current.target == to
                && a.volume <= u16::from(safe) && a.muted == muted);
            (after, ok)
        }
        Request::LimitSpeaker { target, ceiling, mute } => {
            let mut live = before;
            if *mute && !live.muted {
                let sent = allowed() && backend.set_mute(target, true);
                let Some(next) = backend.audio() else { return (None, false) };
                if !sent || !request.valid_for(&next, false) || !next.muted {
                    return (Some(next), false);
                }
                live = next;
            }
            let safe = audio_mixer::hotplug_volume(live.volume, *ceiling);
            if live.volume <= u16::from(safe) { return (Some(live), true); }
            let sent = allowed() && backend.set_volume(target, safe);
            let after = backend.audio();
            let ok = sent && after.as_ref().is_some_and(|a| request.valid_for(a, false)
                && a.volume == u16::from(safe) && a.muted == live.muted);
            (after, ok)
        }
        Request::Switch { to, .. } => {
            let wrote = allowed() && backend.select(to);
            // Never reuse the old device's volume or mute after a switch.
            let after = backend.audio();
            let ok = wrote && after.as_ref().is_some_and(|a| a.current.target == *to);
            (after, ok)
        }
        Request::Unmute { target, seen } => {
            let wrote = allowed() && backend.set_mute(target, false);
            let after = backend.audio();
            let ok =
                wrote && after.as_ref().is_some_and(|a| a.current.target == *target && a.volume == *seen && !a.muted);
            (after, ok)
        }
        Request::Levels { target, volume, mute } => {
            // Honor explicit mute first. Unmute is a separate, verified action.
            if *mute {
                let wrote = allowed() && backend.set_mute(target, true);
                let after = backend.audio();
                let ok = wrote
                    && after
                        .as_ref()
                        .is_some_and(|a| a.current.target == *target && a.volume == before.volume && a.muted);
                if !ok || volume.is_none() {
                    return (after, ok);
                }
            }
            let Some(pct) = *volume else {
                return (Some(before), false);
            };
            let wrote = allowed() && backend.set_volume(target, pct);
            let after = backend.audio();
            let ok = wrote
                && after.as_ref().is_some_and(|a| {
                    a.current.target == *target && a.volume == u16::from(pct) && a.muted == (*mute || before.muted)
                });
            (after, ok)
        }
    }
}

fn adjust_radio(
    backend: &mut impl Backend,
    request: RadioRequest,
    require_opposite_readback: bool,
    allowed: &dyn Fn() -> bool,
) -> (Radios, bool, RadioError) {
    let before = backend.radios();
    if !allowed() {
        return (before, false, RadioError::Unconfirmed);
    }
    // Never drop Wi-Fi or engage Airplane mode while an SSH management session is active.
    if request.disables_wifi() && before.ssh_active {
        return (before, false, RadioError::SshSessionActive);
    }
    match request.current_state(&before) {
        RadioState::Unavailable => return (before, false, RadioError::Unavailable),
        RadioState::Unknown => return (before, false, RadioError::Unconfirmed),
        RadioState::On | RadioState::Off => {}
    }
    // A queued native Airplane press cannot reuse a replaced preflight
    // when the worker first sees that the requested state is already current.
    if require_opposite_readback && request.satisfied_by(&before) {
        return (before, false, RadioError::Unconfirmed);
    }
    let wrote = allowed() && backend.set_radio(request);
    backend.invalidate_radio_cache();
    let mut after = backend.radios();
    if wrote && request.satisfied_by(&after) {
        return (after, true, RadioError::None);
    }
    if wrote
        && matches!(request, RadioRequest::Bluetooth(_))
        && request.current_state(&after) != RadioState::Unavailable
    {
        // BlueZ + Qualcomm btqca/hci0 can take 200-1200ms after `rfkill unblock bluetooth`
        // to finish firmware init before `Powered: yes` settles. Poll with cache invalidation
        // and bounded `bluetoothctl power on` retries (strictly BT-only).
        let settle_start = Instant::now();
        let mut power_on_retries: u8 = 0;
        let mut polls: u8 = 0;
        while polls < BT_SETTLE_MAX_POLLS {
            let elapsed = settle_start.elapsed();
            if elapsed >= BT_SETTLE_TIMEOUT || !allowed() {
                break;
            }
            let step = BT_SETTLE_POLL_INTERVAL.min(BT_SETTLE_TIMEOUT.saturating_sub(elapsed));
            if !step.is_zero() {
                backend.sleep_settle(step);
            }
            if !allowed() {
                break;
            }
            polls += 1;
            backend.invalidate_radio_cache();
            after = backend.radios();
            if request.satisfied_by(&after) {
                return (after, true, RadioError::None);
            }
            if request.current_state(&after) == RadioState::Unavailable {
                break;
            }
            if matches!(request, RadioRequest::Bluetooth(true))
                && power_on_retries < BT_POWER_ON_MAX_RETRIES
                && allowed()
            {
                power_on_retries += 1;
                let _ = backend.retry_bluetooth_power_on();
                backend.invalidate_radio_cache();
                after = backend.radios();
                if request.satisfied_by(&after) {
                    return (after, true, RadioError::None);
                }
                if request.current_state(&after) == RadioState::Unavailable {
                    break;
                }
            }
        }
    }
    let err = if request.current_state(&after) == RadioState::Unavailable {
        RadioError::Unavailable
    } else {
        RadioError::Unconfirmed
    };
    (after, false, err)
}

#[cfg(test)]
fn execute_wifi(
    backend: &mut impl Backend,
    request: &WifiRequest,
    allowed: &dyn Fn() -> bool,
) -> (Option<WifiSnapshot>, Option<Radios>, RadioError, Option<String>) {
    execute_wifi_with_retry(backend, request, allowed, &mut None)
}

fn execute_wifi_with_retry(
    backend: &mut impl Backend,
    request: &WifiRequest,
    allowed: &dyn Fn() -> bool,
    saved_retry: &mut Option<WifiAp>,
) -> (Option<WifiSnapshot>, Option<Radios>, RadioError, Option<String>) {
    if !allowed() {
        return (None, None, RadioError::Unconfirmed, None);
    }
    match request {
        WifiRequest::Scan => {
            let snap = backend.wifi_snapshot(true);
            (Some(snap), None, RadioError::None, None)
        }
        WifiRequest::Connect { ssid, psk, security, hidden } => {
            let radios = backend.radios();
            let before = backend.wifi_snapshot(false);
            let active_wifi = before.detail.is_some()
                || before.saved.iter().any(|s| s.active)
                || before.networks.iter().any(|n| n.in_use);
            if radios.ssh_active && active_wifi {
                return (
                    Some(before),
                    Some(radios),
                    RadioError::SshSessionActive,
                    Some("Blocked while an SSH session is active".into()),
                );
            }
            if !allowed() {
                return (Some(before), Some(radios), RadioError::Unconfirmed, None);
            }
            if radios.wifi != RadioState::On || radios.airplane_mode == RadioState::On {
                return (Some(before), Some(radios), RadioError::Unavailable, Some("Wi-Fi unavailable".into()));
            }
            match backend.wifi_connect(ssid, psk.as_deref(), *security, *hidden) {
                Ok(()) => {
                    let snap = backend.wifi_snapshot(false);
                    (Some(snap), Some(radios), RadioError::None, Some(format!("Connected to {ssid}")))
                }
                Err(msg) => {
                    let snap = backend.wifi_snapshot(false);
                    (Some(snap), Some(radios), RadioError::Unconfirmed, Some(msg.to_owned()))
                }
            }
        }
        WifiRequest::ConnectAp { ap, psk, manual_retry } => {
            let radios = backend.radios();
            let before = backend.wifi_snapshot(false);
            let active = before.detail.is_some() || before.saved.iter().any(|p| p.active)
                || before.networks.iter().any(|n| n.in_use);
            if radios.ssh_active && active {
                return (Some(before), Some(radios), RadioError::SshSessionActive,
                    Some("Blocked while an SSH session is active".into()));
            }
            if !allowed() || radios.wifi != RadioState::On || ap.matches(&before).is_none()
                || (*manual_retry && (psk.is_none() || !ap.saved_retry_matches(&before)))
                || (psk.is_none() && ap.saved_uuid.is_some()
                    && before.exact_ap(&ap.bssid).and_then(|n| n.saved_uuid.as_ref()) != ap.saved_uuid.as_ref())
            {
                return (Some(before), Some(radios), RadioError::Unconfirmed,
                    Some("Wi-Fi access point changed. Scan and select it again.".into()));
            }
            let result = if ap.matches(&before) == Some(true) {
                Ok(())
            } else {
                backend.wifi_connect_ap(ap, psk.as_deref(), allowed)
            };
            let after = if allowed() { backend.wifi_snapshot(false) } else { WifiSnapshot::default() };
            match result {
                Ok(()) if allowed() && ap.readback_confirmed(&after) =>
                    (Some(after), Some(radios), RadioError::None, Some(format!("Connected to {}", ap.ssid))),
                Ok(()) => (Some(after), Some(radios), RadioError::Unconfirmed,
                    Some("Wi-Fi connection not confirmed for the selected access point.".into())),
                Err(msg) => {
                    // This is only a neutral option after a real attempt
                    // failed, not a classification of the backend's error.
                    if allowed() && (psk.is_none() || *manual_retry)
                        && ap.saved_retry_matches(&before) && ap.saved_retry_matches(&after)
                    {
                        *saved_retry = Some(ap.clone());
                    }
                    (Some(after), Some(radios), RadioError::Unconfirmed, Some(msg.into()))
                }
            }
        }
        WifiRequest::ReconnectSaved { uuid } => {
            let radios = backend.radios();
            let before = backend.wifi_snapshot(false);
            let active_other = before
                .saved
                .iter()
                .any(|s| s.active && s.uuid != *uuid)
                || (before.detail.is_some() && !before.saved.iter().any(|s| s.active && s.uuid == *uuid));
            if radios.ssh_active && active_other {
                return (
                    Some(before),
                    Some(radios),
                    RadioError::SshSessionActive,
                    Some("Blocked while an SSH session is active".into()),
                );
            }
            if !allowed() {
                return (Some(before), Some(radios), RadioError::Unconfirmed, None);
            }
            match backend.wifi_reconnect_saved(uuid) {
                Ok(()) => {
                    let snap = backend.wifi_snapshot(false);
                    (Some(snap), Some(radios), RadioError::None, Some("Connected".into()))
                }
                Err(msg) => {
                    let snap = backend.wifi_snapshot(false);
                    (Some(snap), Some(radios), RadioError::Unconfirmed, Some(msg.to_owned()))
                }
            }
        }
        WifiRequest::ForgetSaved { uuid } => {
            let radios = backend.radios();
            let before = backend.wifi_snapshot(false);
            let target_active = before.saved.iter().any(|s| s.uuid == *uuid && s.active);
            if radios.ssh_active && (target_active || before.saved.is_empty()) {
                return (
                    Some(before),
                    Some(radios),
                    RadioError::SshSessionActive,
                    Some("Blocked while an SSH session is active".into()),
                );
            }
            if !allowed() {
                return (Some(before), Some(radios), RadioError::Unconfirmed, None);
            }
            match backend.wifi_forget_saved(uuid) {
                Ok(()) => {
                    let snap = backend.wifi_snapshot(false);
                    (Some(snap), Some(radios), RadioError::None, Some("Network forgotten".into()))
                }
                Err(msg) => {
                    let snap = backend.wifi_snapshot(false);
                    (Some(snap), Some(radios), RadioError::Unconfirmed, Some(msg.to_owned()))
                }
            }
        }
        WifiRequest::DisconnectAssociation(lease) => {
            backend.invalidate_radio_cache();
            let radios = backend.radios();
            let live = || allowed() && lease.fresh(Instant::now());
            let result = if radios.ssh_active {
                Err(RadioError::SshSessionActive)
            } else if radios.wifi != RadioState::On || radios.airplane_mode == RadioState::On {
                Err(RadioError::Unavailable)
            } else if !live() {
                Err(RadioError::Unconfirmed)
            } else {
                // The concrete owner must re-read and compare the target
                // immediately before submitting a deactivation for that object.
                backend.wifi_disconnect_exact(&lease.target, &live)
            };
            let (error, status) = match result {
                Ok(()) => (RadioError::None, "Wi-Fi disconnect requested."),
                Err(RadioError::SshSessionActive) => (RadioError::SshSessionActive,
                    "Blocked while an SSH session is active"),
                Err(RadioError::Unavailable) => (RadioError::Unavailable, "No confirmed Wi-Fi connection"),
                Err(_) => (RadioError::Unconfirmed, "Wireless change not confirmed."),
            };
            let after = live().then(|| backend.wifi_snapshot(false));
            (after, Some(radios), error, Some(status.into()))
        }
        #[cfg(test)]
        WifiRequest::DisconnectActive => {
            let radios = backend.radios();
            let error = if radios.ssh_active { RadioError::SshSessionActive }
                else { RadioError::Unconfirmed };
            (None, Some(radios), error, None)
        }
    }
}

/// Stamped by the slow worker at observation, not by repaint or delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NetworkObservation {
    generation: u64,
    at: Instant,
}

impl NetworkObservation {
    fn fresh(self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < NETWORK_OBSERVATION_VALID
    }

    fn wifi_fresh(self, now: Instant) -> bool {
        now.checked_duration_since(self.at).is_some_and(|age| age < WIFI_LINK_VALID)
    }

    fn follows(self, previous: Self) -> bool {
        self.generation >= previous.generation && self.at >= previous.at
    }

    fn supersedes(self, previous: Self) -> bool {
        self.follows(previous) && (self.generation != previous.generation || self.at != previous.at)
    }

    // A new detail worker must have been allocated after the revoked
    // generation. A pre-edge worker may finish sampling later (e.g. after
    // resume); a fresh timestamp cannot restamp that old ownership.
    fn new_detail_after(self, floor: Self) -> bool {
        self.generation > floor.generation && self.at >= floor.at
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveHealthKind { Battery, Bluetooth }

enum LiveHealthSample {
    Battery(Battery),
    Bluetooth(super::telemetry::Bluetooth),
}

#[derive(Default)]
struct LiveHealthRead {
    queued: bool,
    active: Option<NetworkObservation>,
    next_at: Option<Instant>,
    retried: bool,
    settling: bool,
}

impl LiveHealthRead {
    fn queue(&mut self, now: Instant) {
        if self.active.is_none() && !self.queued && self.next_at.is_none_or(|at| now >= at) {
            self.queued = true;
        }
    }
    fn request(&mut self) {
        // An actual manual refresh coalesces with in-flight/queued work.
        if !self.pending() { self.next_at = None; }
    }
    fn pending(&self) -> bool { self.queued || self.active.is_some() }
    fn deadline(&self) -> Option<Instant> {
        (!self.pending()).then_some(self.next_at).flatten()
    }
    fn finish(&mut self, ticket: NetworkObservation, now: Instant, incomplete: bool) {
        let retry = self.settling || (incomplete && !self.retried);
        self.retried = incomplete || self.settling;
        self.settling = false;
        // Preserve original cadence, but bound retries if an executor
        // unexpectedly returned after even its entire observation lease.
        self.next_at = Some((ticket.at + if retry { LIVE_HEALTH_RETRY } else { LIVE_HEALTH_RECHECK })
            .max(now + Duration::from_millis(250)));
    }
    fn revoke(&mut self, settling: bool) {
        *self = Self { settling, ..Self::default() };
    }
}

fn observed_wifi_power(wifi: Wifi) -> RadioState {
    match wifi {
        Wifi::Connected | Wifi::Connecting => RadioState::On,
        Wifi::Blocked => RadioState::Off,
        Wifi::Unavailable => RadioState::Unavailable,
        // Disconnected does not prove the power bit.
        Wifi::Unknown | Wifi::Disconnected => RadioState::Unknown,
    }
}

fn observed_bluetooth_power(power: BluetoothPower) -> RadioState {
    match power {
        BluetoothPower::On => RadioState::On,
        BluetoothPower::Off => RadioState::Off,
        BluetoothPower::Unavailable => RadioState::Unavailable,
        BluetoothPower::Unknown => RadioState::Unknown,
    }
}

fn output_to_mixer_device(output: &Output, volume: u16, muted: bool) -> Option<AudioOutputDevice> {
    if mono_inlet_target(&output.target) { return None; }
    let (id, combined) = match &output.target {
        Target::Pulse { name, .. } => (name.clone(), format!("{name} {}", output.label)),
        Target::PulsePort { name, port, .. } => (name.clone(), format!("{name} {port} {}", output.label)),
        Target::Wire { id, name, .. } => (id.to_string(), format!("{name} {}", output.label)),
    };
    let lower = combined.to_ascii_lowercase();
    let device_kind = if lower.contains("bluez") || lower.contains("bluetooth") {
        if lower.contains("headset") || lower.contains("hfp") || lower.contains("hsp") {
            AudioDeviceKind::BluetoothHandsfree
        } else {
            AudioDeviceKind::BluetoothA2dp
        }
    } else if lower.contains("headphone") || lower.contains("headset") || output.label.contains("耳机") {
        AudioDeviceKind::WiredHeadphones
    } else if lower.contains("hdmi") || lower.contains("displayport") {
        AudioDeviceKind::HdmiDisplayPort
    } else if lower.contains("usb") || lower.contains("dock") {
        AudioDeviceKind::UsbAudio
    } else {
        AudioDeviceKind::BuiltInSpeakers
    };
    Some(AudioOutputDevice {
        id,
        friendly_name: output.label.clone(),
        device_kind,
        volume_pct: volume.min(150) as u8,
        muted,
        is_default: true,
        bluetooth_codec: None,
    })
}

// The budget applies to the complete set of read-only audio commands, not once per child.
const DRAWER_LEVEL_BUDGET: Duration = Duration::from_millis(50);

// The legacy Host expresses Bluetooth power as a class operation. Bind its
// real command boundary to the onboard device without changing independent,
// explicitly requested Wi-Fi/airplane controls.
struct OnboardRadioExec<E> {
    inner: E,
    request: Option<RadioRequest>,
    refusal: Option<RadioError>,
}

impl<E: host::Executor> OnboardRadioExec<E> {
    fn new(inner: E) -> Self { Self { inner, request: None, refusal: None } }

    // An explicit disable needs positive evidence from both socket tables.
    // A missing table is not proof of an active session, nor permission to write.
    fn check_management_link(&mut self) -> Result<(), RadioError> {
        if self.inner.ssh_env_active() { return Err(RadioError::SshSessionActive); }
        let mut complete = true;
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            match self.inner.read_proc_net_tcp(path) {
                Some(text) if host::proc_net_has_established_ssh(&text) =>
                    return Err(RadioError::SshSessionActive),
                Some(text) if text.lines().next().is_some_and(|header|
                    header.split_whitespace().any(|key| key == "local_address")
                    && header.split_whitespace().any(|key| key == "st")) => {}
                _ => complete = false,
            }
        }
        if complete { Ok(()) } else { Err(RadioError::Unconfirmed) }
    }
}
impl<E: host::Executor> host::Executor for OnboardRadioExec<E> {
    fn begin(&mut self, deadline: Instant) { self.inner.begin(deadline); }
    fn track_output_policy(&self) -> bool { self.inner.track_output_policy() }
    fn qam_pulse_peer(&self) -> Option<(String, u64, u64)> { self.inner.qam_pulse_peer() }
    fn invalidate_radio_cache(&mut self) { self.inner.invalidate_radio_cache(); }
    fn sleep_settle(&mut self, t: Duration) { self.inner.sleep_settle(t); }
    fn ssh_env_active(&self) -> bool { self.inner.ssh_env_active() }
    fn read_proc_net_tcp(&mut self, path: &str) -> Option<String> { self.inner.read_proc_net_tcp(path) }
    fn list_power_supplies(&mut self) -> Option<Vec<String>> { self.inner.list_power_supplies() }
    fn read_power_supply_field(&mut self, name: &str, field: &str) -> Option<String> {
        self.inner.read_power_supply_field(name, field)
    }
    fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
        use super::bluez_manager as bt;
        // Re-check each write, including every retry/fallback. SSH may become
        // active after the UI and initial worker snapshots. A refusal is sticky
        // for the current radio request, never for independent Bluetooth jobs.
        let required = match (tool, args) {
            ("/usr/bin/nmcli" | "nmcli", [.., "radio", "wifi", "off"]) |
            ("rfkill", ["block", "wifi"]) => Some(RadioRequest::Wifi(false)),
            ("/usr/bin/nmcli" | "nmcli", [.., "radio", "all", "off"]) |
            ("rfkill", ["block", "all"]) => Some(RadioRequest::Airplane(true)),
            ("bluetoothctl", ["power", "off"]) if self.request == Some(RadioRequest::Airplane(true)) =>
                self.request,
            _ => None,
        };
        if let Some(required) = required {
            if self.request != Some(required) {
                self.refusal = Some(RadioError::Unconfirmed);
                return None;
            }
            if self.refusal.is_none() { self.refusal = self.check_management_link().err(); }
            if self.refusal.is_some() { return None; }
        }
        match (tool, args) {
            ("rfkill", ["block" | "unblock", "bluetooth"]) => {
                let raw = self.inner.command("rfkill", &["list", "0"])?;
                let entries = bt::parse_rfkill_list(&raw);
                let cmd = bt::build_rfkill_bluetooth_cmd(args[0] == "block", bt::find_bluetooth_rfkill(&entries)).ok()?;
                self.inner.command("rfkill", &[&cmd.args[0], &cmd.args[1]])
            }
            ("bluetoothctl", ["power", "on" | "off"]) => {
                let power = if args[1] == "on" { "true" } else { "false" };
                self.inner.command("/usr/bin/busctl", &["--system", "set-property", "org.bluez", "/org/bluez/hci0",
                    "org.bluez.Adapter1", "Powered", "b", power])
            }
            ("bluetoothctl", ["show"]) => {
                let raw = self.inner.command("/usr/bin/cat", &["/sys/class/bluetooth/hci0/address"])?;
                let mac = bt::normalize_mac(raw.trim()).ok()?;
                self.inner.command("bluetoothctl", &["show", &mac])
            }
            _ => self.inner.command(tool, args),
        }
    }
}

#[cfg(test)]
#[test]
fn onboard_job_rechecks_ssh_before_each_fallback_and_reports_the_cause() {
    // Run the real worker dispatcher against an in-memory command sink only.
    #[derive(Default)]
    struct Fixture { drop_tcp6: bool, active: bool, attempts: Vec<String> }
    impl host::Executor for Fixture {
        fn ssh_env_active(&self) -> bool { self.active }
        fn read_proc_net_tcp(&mut self, path: &str) -> Option<String> {
            (!self.drop_tcp6 || path != "/proc/net/tcp6")
                .then(|| "sl local_address rem_address st\n".to_owned())
        }
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            match (tool, args) {
                ("rfkill", ["-n", "-o", "TYPE,SOFT,HARD"]) =>
                    Some("wlan unblocked unblocked\nbluetooth unblocked unblocked\n".into()),
                ("/usr/bin/nmcli", [.., "radio", "wifi"]) => Some("enabled\n".into()),
                ("/usr/bin/cat", ["/sys/class/bluetooth/hci0/address"]) => Some("00:11:22:33:44:55".into()),
                ("bluetoothctl", ["show", "00:11:22:33:44:55"]) => Some("Powered: yes\n".into()),
                ("/usr/bin/nmcli", [.., "radio", "all" | "wifi", "off"]) => {
                    self.attempts.push("first nmcli attempt (failed)".into());
                    self.active = true; // a management session begins before the fallback
                    None
                }
                _ => panic!("unexpected command at the physical boundary: {tool} {args:?}"),
            }
        }
    }
    for request in [RadioRequest::Wifi(false), RadioRequest::Airplane(true)] {
        for missing in [false, true] {
            let mut host = host::Host { exec: OnboardRadioExec::new(Fixture {
                drop_tcp6: missing, ..Default::default()
            }) };
            let job = Job { radio: Some(request), ..Default::default() };
            let report = execute_onboard(&mut host, &job, &|| true);
            assert_eq!(report.radio_error, if missing { RadioError::Unconfirmed } else { RadioError::SshSessionActive });
            assert_eq!(host.exec.inner.attempts.len(), usize::from(!missing));
            assert_eq!(host.exec.request, None);
            assert_eq!(host.exec.refusal, None);
        }
    }
}

struct LevelExec<'a, E>(&'a mut E);

impl<E: host::Executor> host::Executor for LevelExec<'_, E> {
    fn begin(&mut self, deadline: Instant) { self.0.begin(deadline); }

    fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
        // Reuse the checked audio parser and its before/after identity check. In
        // particular the Wire fallback must not spawn a full wpctl status walk.
        match (tool, args) {
            ("pactl", ["get-default-sink"] | ["--format=json", "list", "sinks"]
                | ["list", "short", "sinks"] | ["get-sink-volume" | "get-sink-mute", _])
            | ("wpctl", ["inspect" | "get-volume", _]) => self.0.command(tool, args),
            _ => None,
        }
    }
}

/// Read a named inactive sink with the same index/serial and level parsers
/// as the regular backend. This adapter only exposes read-only calls; the
/// selected inactive sink is never advertised to the UI as a real default.
struct StandbyLevelExec<'a, E> { exec: &'a mut E, target: &'a Target }
impl<E: host::Executor> host::Executor for StandbyLevelExec<'_, E> {
    fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
        match (self.target, tool, args) {
            (Target::Pulse { name, .. } | Target::PulsePort { name, .. }, "pactl", ["get-default-sink"]) =>
                Some(name.clone()),
            (Target::Pulse { .. } | Target::PulsePort { .. }, "pactl",
                ["--format=json", "list", "sinks"] | ["list", "short", "sinks"] |
                ["get-sink-volume" | "get-sink-mute", _]) => self.exec.command(tool, args),
            (Target::Wire { id, .. }, "wpctl", ["inspect", "@DEFAULT_AUDIO_SINK@"]) =>
                self.exec.command(tool, &["inspect", &id.to_string()]),
            (Target::Wire { id, .. }, "wpctl", ["get-volume", seen]) if seen.parse::<u32>().ok() == Some(*id) =>
                self.exec.command(tool, args),
            _ => None,
        }
    }
}

fn standby_levels<E: host::Executor>(host: &mut host::Host<E>, target: &Target) -> Option<(u16, bool)> {
    let audio = host::Host { exec: StandbyLevelExec { exec: &mut host.exec, target } }.audio()?;
    (&audio.current.target == target).then_some((audio.volume, audio.muted))
}

fn execute_host<E: host::Executor>(host: &mut host::Host<E>, job: &Job, running: &dyn Fn() -> bool) -> Report {
    if job.read_levels {
        execute(&mut host::Host { exec: LevelExec(&mut host.exec) }, job, running)
    } else {
        execute_with_audio(host, job, running, |h, req, muted, fresh|
            adjust_audio_with_standby(h, req, muted, fresh, standby_levels))
    }
}

// Scope refusals to a single job and return their exact reason even if a later
// read succeeds or the connection has already closed by readback time.
fn execute_onboard<E: host::Executor>(
    host: &mut host::Host<OnboardRadioExec<E>>, job: &Job, running: &dyn Fn() -> bool,
) -> Report {
    host.exec.request = job.radio;
    host.exec.refusal = None;
    let mut report = execute_host(host, job, running);
    if let Some(reason) = host.exec.refusal.take() {
        report.radio_error = reason;
        if let Some((_, result)) = report.qam_radio_result.as_mut() {
            *result = Err(reason);
        }
    }
    host.exec.request = None;
    report
}

fn execute<B: Backend>(backend: &mut B, job: &Job, running: impl Fn() -> bool) -> Report {
    execute_with_audio(backend, job, running, adjust_audio)
}

// Pure backend adapter: the caller supplies the exact scoped current
// permission check. Tests can exercise wrong-readback and refusal with
// in-memory IO; production supplies only WriteTicket::live plus job timing.
fn execute_adaptive_light<B:Backend>(backend:&mut B,job:&Job,ticket:&adaptive::WriteTicket,
    key:&Backlight,raw:u32,before:Option<&Light>,valid:&dyn Fn()->bool,running:&dyn Fn()->bool)
    ->(Option<Light>,bool)
{
    let wrote=key.max>0 && &ticket.panel.key==key && ticket.desired==raw
        && job.light_seen_raw==Some(ticket.panel.raw)
        && before.is_some_and(|l|l.matches_write(key,Some(ticket.panel.raw)))
        && valid() && backend.set_adaptive_light(ticket,valid);
    if !running(){return (None,true);}
    let after=backend.light();
    let error=!wrote || !valid() || !after.as_ref().is_some_and(|l|l.id==*key && l.raw==raw);
    (after,error)
}

fn execute_with_audio<B: Backend>(backend: &mut B, job: &Job, running: impl Fn() -> bool,
    apply_audio: impl Fn(&mut B, &Request, bool, &dyn Fn() -> bool) -> (Option<Audio>, bool)) -> Report {
    execute_with_proofs(backend, job, running, apply_audio, adaptive::WriteTicket::live)
}

fn execute_with_proofs<B: Backend>(backend: &mut B, job: &Job, running: impl Fn() -> bool,
    apply_audio: impl Fn(&mut B, &Request, bool, &dyn Fn() -> bool) -> (Option<Audio>, bool),
    adaptive_live: impl Fn(&adaptive::WriteTicket) -> bool) -> Report {
    let started = Instant::now();
    backend.begin(started + if job.read_levels { DRAWER_LEVEL_BUDGET } else { Duration::from_secs(3) });
    let mut report = Report { network_generation: job.network_generation, ..Report::default() };
    if job.read_sysfs || job.read_radios || job.radio.is_some() || job.wifi.is_some() {
        // The provider shares RF/BlueZ probes inside this cycle only.
        backend.invalidate_radio_cache();
    }
    if let Some((key, pct)) = &job.light {
        let queued = job.light_queued_at.or(job.queued_at).unwrap_or(started);
        let fresh = || running() && queued.elapsed() < Duration::from_secs(2);
        let raw = key.raw_target(*pct);
        let before = backend.light();
        if let Some(ticket)=job.adaptive_light.as_ref() {
            let valid=||fresh() && adaptive_live(ticket);
            // Never use the generic path/name fallback for automatic intent.
            // Revoking only this ticket does not revoke audio in this job.
            (report.light,report.light_error)=execute_adaptive_light(backend,job,ticket,key,raw,
                before.as_ref(),&valid,&running);
            if !running(){return report;}
        } else if key.max > 0
            && before.as_ref().is_some_and(|l| l.matches_write(key, job.light_seen_raw))
            && fresh()
        {
            let wrote = backend.set_light(key, raw);
            if !running() {
                return report;
            }
            report.light = backend.light();
            report.light_error = !wrote || !report.light.as_ref().is_some_and(|l| l.id == *key && l.raw == raw);
        } else {
            // A second probe could hide the disconnect from complete().
            report.light = before;
            report.light_error = true;
        }
    } else if job.read_sysfs || job.read_levels {
        report.light = backend.light();
    }
    // Do not start an audio probe from a combined refresh revoked during
    // the panel operation. The next generation has its own fresh snapshot.
    if (job.read_sysfs || job.read_levels || job.light.is_some()) && !running() {
        return report;
    }
    if job.audio.is_some() || job.read_audio || job.read_levels {
        // This is capture start, not receipt delivery; a graph cutover
        // during a slow read must not renew a physical hotplug lease.
        report.audio_route_sampled_at = Some(Instant::now());
    }
    if let Some(req) = &job.audio {
        let queued = job.audio_queued_at.or(job.queued_at).unwrap_or(started);
        let audio_fresh = || running() && queued.elapsed() < Duration::from_secs(2)
            && job.hotplug_live()
            && match req {
                Request::QamOutput { ticket, .. } => ticket.live(Instant::now()),
                _ => true,
            };
        let scoped_pulse = if let Request::QamOutput { ticket, .. } = req {
            ticket.pulse_switch.as_ref().map(|switch| {
                ticket.deadline.min(switch.sampled_at + QAM_PULSE_ROUTE_VALID)
            })
        } else { None };
        if let Some(until) = scoped_pulse {
            backend.begin(until.min(queued + Duration::from_secs(2)));
        }
        let (audio, ok) = apply_audio(backend, req, job.require_muted, &audio_fresh);
        if scoped_pulse.is_some() {
            // Keep the original unrelated mixer/mic and radio budgets.
            backend.begin(started + Duration::from_secs(3));
        }
        report.audio = audio;
        report.audio_error = !ok;
    } else if job.read_settings_output && job.read_audio && !job.read_levels {
        (report.audio,report.settings_output)=backend.settings_audio_read();
    } else if job.read_audio && job.qam_pulse_invocation.is_some() {
        (report.audio, report.qam_pulse) = backend.qam_pulse_read();
    } else if job.read_audio || job.read_levels {
        report.audio = backend.audio();
    }
    if (job.read_audio || job.read_levels || job.audio.is_some()) && !running() {
        return report;
    }
    if let Some(req) = job.radio {
        let queued = job.radio_queued_at.or(job.queued_at).unwrap_or(started);
        let radio_fresh = || running() && queued.elapsed() < RADIO_FRESH_WINDOW;
        let sample_at = Instant::now();
        backend.begin(sample_at + RADIO_JOB_DEADLINE);
        let require_opposite = job.qam_radio_id.is_some() && matches!(req, RadioRequest::Airplane(_));
        let (radios, ok, err) = adjust_radio(backend, req, require_opposite, &radio_fresh);
        report.radios = Some(radios);
        report.radio_sampled_at = Some(sample_at);
        report.radio_error = if ok { RadioError::None } else { err };
        if let Some(id) = job.qam_radio_id {
            let result = match req.current_state(&radios) {
                RadioState::On if ok => Ok(true),
                RadioState::Off if ok => Ok(false),
                _ if err != RadioError::None => Err(err),
                _ => Err(RadioError::Unconfirmed),
            };
            report.qam_radio_result = Some((id, result));
        }
    } else if job.read_radios && running() {
        let sample_at = Instant::now();
        backend.begin(sample_at + Duration::from_millis(1200));
        report.radios = Some(backend.radios());
        report.radio_sampled_at = Some(sample_at);
    }
    if let Some(req) = &job.mixer {
        let ticket = job.qam_mixer_ticket.as_ref();
        let queued = job.mixer_queued_at.or(job.queued_at).unwrap_or(started);
        let deadline = ticket.map_or(queued + MIXER_WRITE_WINDOW, QamMixerTicket::deadline);
        let fresh = || running() && Instant::now() < deadline
            && ticket.is_none_or(|t| t.lease.load(Ordering::Acquire) && job.track_route_live(t));
        let mut ok = false;
        if fresh() {
            ok = match req {
                MixerRequest::QamStreamVolume { intent, max_safe_volume_pct } => {
                    // A QAM track request must have passed exact admission.
                    backend.begin(deadline.min(Instant::now() + MIXER_PROBE_BUDGET));
                    ticket.is_some() && backend.set_qam_stream_volume(intent, *max_safe_volume_pct, &fresh)
                }
                MixerRequest::MicMute { target, muted } => {
                    backend.begin(deadline.min(Instant::now() + MIXER_PROBE_BUDGET));
                    backend.set_mic_mute(target, *muted, &fresh)
                }
                MixerRequest::MicGain { target, volume_pct } => {
                    backend.begin(deadline.min(Instant::now() + MIXER_PROBE_BUDGET));
                    backend.set_mic_gain(target, *volume_pct, &fresh)
                }
                MixerRequest::DefaultSource { source_id } => {
                    backend.set_default_source(source_id)
                }
                MixerRequest::SetCardProfile {
                    card_name,
                    profile_name,
                } => backend.set_bt_card_profile(card_name, profile_name),
            };
            if running() && (ticket.is_none() || fresh()) {
                let sample_at = Instant::now();
                let probe_deadline = sample_at + MIXER_PROBE_BUDGET;
                backend.begin(if ticket.is_some() { deadline.min(probe_deadline) } else { probe_deadline });
                let actual = backend.mixer_snapshot_for(job.mixer_priority());
                // In a signed QAM request, a late readback isn't even usable
                // as a passive publication: its original request is no longer live.
                if running() && (ticket.is_none() || fresh()) {
                    report.mixer = Some(actual);
                    report.mixer_sampled_at = Some(sample_at);
                }
            }
        }
        if let Some(ticket) = ticket {
            let track_intent = match req {
                MixerRequest::QamStreamVolume { intent, .. } => Some(intent),
                _ => None,
            };
            report.qam_mixer_receipt = Some(ticket.report_from_worker(
                Instant::now(), ok, report.mixer.as_ref(), track_intent));
        } else {
            report.mixer_error = Some(!ok);
        }
    } else if job.read_mixer && running() {
        let sample_at = Instant::now();
        backend.begin(sample_at + MIXER_PROBE_BUDGET);
        report.mixer = Some(backend.mixer_snapshot_for(job.mixer_priority()));
        report.mixer_sampled_at = Some(sample_at);
    }
    if let Some(req) = &job.wifi {
        let queued = job.wifi_queued_at.or(job.queued_at).unwrap_or(started);
        let wifi_fresh = || running() && queued.elapsed() < WIFI_JOB_DEADLINE;
        let preflight_at = Instant::now();
        backend.begin(preflight_at + WIFI_JOB_DEADLINE);
        let mut saved_retry = None;
        let (mut snap, radios, mut err, mut msg) =
            execute_wifi_with_retry(backend, req, &wifi_fresh, &mut saved_retry);
        // A blocking command may return after its admitted deadline. In that
        // case neither its result nor a successful-looking snapshot is a receipt.
        if req.changes_association() && !wifi_fresh() {
            snap = None;
            err = RadioError::Unconfirmed;
            msg = Some("Wireless change not confirmed.".into());
            saved_retry = None;
        }
        if let Some(ticket) = job.wifi_join_ticket {
            report.wifi_join_reply = Some(WifiJoinReply {
                ticket, at: Instant::now(),
                result: if err == RadioError::None { Ok(()) } else { Err(err) },
                saved_retry,
            });
        }
        report.wifi_read_finished = snap.as_ref().map(|_| Instant::now());
        report.wifi = snap;
        if report.radio_sampled_at.is_none() && let Some(r) = radios {
            // These bits were read before the Wi-Fi action, not when it returned.
            report.radios = Some(r);
            report.radio_sampled_at = Some(preflight_at);
        }
        // Discovery timeout is a missing inventory read, not a failed radio
        // mutation and must not give a connected header a false fault notice.
        if req.changes_association() && err != RadioError::None {
            report.radio_error = err;
        }
        report.wifi_status = msg;
    } else if job.read_wifi && running() {
        // Already on the slow worker; rescan=false never changes radio state.
        backend.begin(Instant::now() + Duration::from_secs(2));
        let (snapshot, scoped, target) = backend.wifi_snapshot_with_details();
        report.wifi = Some(snapshot);
        report.wifi_disconnect_target = target.zip(scoped.as_ref().map(|(_, at)|
            NetworkObservation { generation: job.network_generation, at: *at }));
        report.wifi_route_details = scoped.map(|(group, at)| {
            (group, NetworkObservation { generation: job.network_generation, at })
        });
        report.wifi_read_finished = Some(Instant::now());
    }
    if job.read_sysfs && !job.independent_health && running() {
        // A slow audio query must not consume the telemetry budget.
        // Every power and Wi-Fi helper shares this single deadline.
        let sample_at = Instant::now();
        backend.begin(sample_at + Duration::from_millis(800));
        report.health = backend.telemetry();
        report.health_sampled_at = Some(sample_at);
    }
    if job.read_clock {
        use crate::odin_resume::recovery::global_wake_epoch;
        let wake = global_wake_epoch();
        report.clock_read_at = Some(Instant::now());
        report.clock_wake = Some(wake);
        if let Some(read) = clock::read().filter(|_| global_wake_epoch() == wake) {
            report.clock_window = Some(read.window);
            report.clock = Some((read.utc_minute, read.label));
        }
    }
    if job.read_ethernet && running() {
        // Independent, low-priority read on the existing slow worker. A Wi-Fi
        // radio or scan is neither a prerequisite nor an Ethernet sample.
        let at = Instant::now();
        let deadline = at + ETHERNET_PROBE_BUDGET;
        backend.begin(deadline);
        let result = backend.ethernet_readback();
        if running() {
            let result = result.filter(|_| Instant::now() < deadline);
            report.ethernet_readback = Some((result, NetworkObservation {
                generation: job.network_generation, at,
            }));
        }
    }
    if job.read_default_interfaces && running() {
        // Leave the per-link read's budget intact. This passive sample is only
        // requested by visible Network Details or the Aurora Default Internet
        // summary, never by an AP picker or a regular telemetry poll.
        let at = Instant::now();
        let deadline = at + ETHERNET_PROBE_BUDGET;
        backend.begin(deadline);
        let result = backend.default_route_interfaces();
        if running() {
            let result = if Instant::now() < deadline { result } else { Default::default() };
            report.default_route_interfaces = Some((result, NetworkObservation {
                generation: job.network_generation, at,
            }));
        }
    }
    // Low priority and read-only: all existing job operations precede ALS.
    if let Some(ticket) = job.read_ambient
        && running()
    {
        let at = Instant::now();
        let deadline = at + ambient_light::PROBE_BUDGET;
        backend.begin(deadline);
        let valid = || Instant::now() < deadline && running()
            && job.ambient_permit.as_ref().is_some_and(|permit|permit.live());
        let observed=backend.ambient_lux(&valid);
        if observed.is_ok() && valid(){report.adaptive_panel=backend.adaptive_panel();}
        report.ambient = Some((ticket, at, if valid(){observed}else{Err(AmbientIssue::Stale)}));
    }
    if let Some((_, queued)) = job.read_mono_output
        && !job.read_audio && job.audio.is_none() && !job.read_levels && running()
        && let Some(until) = queued.checked_add(MONO_READ_BUDGET).filter(|due| Instant::now() < *due)
    {
        backend.begin(until);
        report.mono_output = backend.mono_output_read();
    }
    report
}

// The slow worker may finish a healthy new probe between the fast worker's
// pinned write and raw readback. Keep its real capture and arrival times.
struct AmbientReceipt {
    id: u64,
    at: Instant,
    received: Instant,
    sample: Result<ambient_light::Sample, AmbientIssue>,
    panel: Option<adaptive::Panel>,
}

#[derive(Default)]
struct State {
    // Independent of generic radio refresh errors: a failed explicit
    // quick-connect remains visible until a later success/manual refresh.
    bt_quick_pending: Option<u64>,
    // A revoked pending visit still owns this physical worker until it exits.
    // Prevent overlapping native Connect while a wake/exit cancels its scope.
    bt_quick_worker: Option<u64>,
    bt_quick_issue: Option<BtQuickIssue>,
    ambient: ambient_light::Cache,
    held_ambient: Option<AmbientReceipt>,
    adaptive: adaptive::Adaptive,
    resume: Option<(crate::odin_resume::Input, crate::odin_resume::InputStamp)>,
    queued: Job,
    active: Job,
    active_fast: Job,
    audio_gen: u64,
    light_gen: u64,
    light_observation_revision: u64,
    light_route_revision: u64,
    wifi_scan_epoch: u64,
    wifi_receipt_epoch: u64,
    wifi_disconnect_lease: Option<WifiDisconnectLease>,
    report: Report,
    audio_at: Option<Instant>,
    settings_output_attempt_at: Option<Instant>,
    mono_demand: MonoDemand,
    // At most one extracted Settings read before the original remaining slow work.
    settings_audio_yield: bool,
    settings_output_generation: u64,
    settings_output_lease: Option<SettingsOutputLease>,
    audio_retry: Option<Instant>,
    light_retry: Option<Instant>,
    eager_light_at: Option<Instant>,
    // Last completed explicit radio read attempt (scheduling, not authority).
    radios_at: Option<Instant>,
    network_generation: u64,
    radio_observation: Option<NetworkObservation>,
    qam_radio_receipt: Option<QamRadioReceipt>,
    health_observation: Option<NetworkObservation>,
    battery_observation: Option<NetworkObservation>,
    bluetooth_observation: Option<NetworkObservation>,
    health_live_enabled: bool,
    battery_live: LiveHealthRead,
    bluetooth_live: LiveHealthRead,
    // Link evidence has its own clock; a radio/power/BT read cannot renew it.
    wifi_observation: Option<NetworkObservation>,
    wifi_seen: Option<NetworkObservation>,
    wifi_live_enabled: bool,
    // Only a saver-specific snapshot can defer this periodic link read.
    // Explicit reads and workers never consult it; the next full snapshot
    // spends the transition once and immediately restores the link demand.
    saver_link_cached: bool,
    wifi_live_queued: bool,
    wifi_live_active: Option<NetworkObservation>,
    wifi_attempt_at: Option<Instant>,
    wifi_cutover: Option<NetworkObservation>,
    // The scoped Details publication has its own attempt/association floor.
    // Clearing the cached Option cannot erase the authority to reject a
    // late result after passive disconnect, a new association or failure.
    wifi_route_floor: Option<NetworkObservation>,
    // Wake withdraws all three independent read-only network detail groups.
    network_details_wake_floor: Option<NetworkObservation>,
    bluetooth_cutover: Option<NetworkObservation>,
    network_recheck_at: Option<Instant>,
    mixer_at: Option<Instant>,
    mixer_publish_floor: Option<Instant>,
    // Only track evidence, not master gain or the independent microphone.
    mixer_track_floor: Option<Instant>,
    // Retain the last settled Mono boundary across absent/replaced snapshots.
    mixer_mono_cutover: Option<Instant>,
    // UI-facing continuity witness, separate from mixer freshness and mic/master.
    mixer_track_revision: u64,
    // Real global Mono / system Sink / card cutover revision.
    mixer_global_route_revision: u64,
    // Bounded per-stream-ID continuity loss revisions since last global cutover.
    mixer_track_loss_revisions: std::collections::BTreeMap<u32, u64>,
    // Visit-scoped read-only probe targets for focused/visible late mixer rows.
    qam_mixer_probe_targets: Option<(AudioScope, Arc<std::sync::atomic::AtomicBool>, Vec<MixerProbeTarget>)>,
    qam_mixer_probe_dispatched: Vec<MixerProbeTarget>,
    // Level-only reads may omit topology; keep the last complete target inventory.
    mixer_track_inventory: Option<Audio>,
    qam_track_receipt_sample: Option<Instant>,
    // A changed output/card graph may also add or remove a microphone.
    // Negative microphone evidence must not outlive that observation.
    qam_mic_absence_floor: Option<Instant>,
    qam_invocation_generation: u64,
    qam_next_request: u64,
    qam_mixer_receipt: Option<QamMixerReceipt>,
    qam_audio_owner: Option<(AudioScope, Arc<std::sync::atomic::AtomicBool>)>,
    qam_route_generation: u64,
    nav_output_endpoint: Option<NavPlaybackEndpoint>,
    nav_output_route_id: u64,
    qam_pulse_attempt_at: Option<Instant>,
    qam_output_receipt: Option<QamOutputReceipt>,
    network_details_at: Option<Instant>,
    ethernet_visit_attempt: Option<(Instant, Instant)>,
    unplug_guard: HeadphoneUnplugGuard,
    audio_prefs_cache: Option<AudioPrefsCache>,
    #[cfg(test)]
    audio_prefs_override: Option<AudioUiPrefs>,
    refresh: Refresh,
    wake: Vec<egui::Context>,
    shutdown: bool,
    unavailable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtQuickIssue {
    NoCandidate, TargetChanged, TimedOut, Failed, Unavailable, PermissionDenied, Unconfirmed,
}
impl BtQuickIssue {
    fn radio(self) -> RadioError {
        match self {
            Self::NoCandidate | Self::Unavailable | Self::PermissionDenied => RadioError::Unavailable,
            _ => RadioError::Unconfirmed,
        }
    }
    fn note(self) -> &'static str {
        match self {
            Self::NoCandidate => i18n::t!("No disconnected paired Bluetooth devices"),
            Self::TargetChanged => i18n::t!("Bluetooth device changed or pairing was lost"),
            Self::TimedOut => i18n::t!("Bluetooth operation timed out"),
            Self::Failed => i18n::t!("Bluetooth operation failed"),
            Self::Unavailable => i18n::t!("Bluetooth unavailable"),
            Self::PermissionDenied => i18n::t!("Permission denied"),
            Self::Unconfirmed => i18n::t!("Wireless change not confirmed."),
        }
    }
}
impl From<super::bluez_manager::BtNativeFailure> for BtQuickIssue {
    fn from(error: super::bluez_manager::BtNativeFailure) -> Self {
        use super::bluez_manager::BtNativeFailure as E;
        match error {
            E::TimedOut => Self::TimedOut,
            E::TargetChanged => Self::TargetChanged,
            E::DaemonNotRunning | E::ControllerMissing => Self::Unavailable,
            E::PermissionDenied => Self::PermissionDenied,
            E::Unconfirmed | E::Cancelled | E::PromptExpired => Self::Unconfirmed,
            _ => Self::Failed,
        }
    }
}

fn quick_connect_witness(
    adapter: &str, explicit_mac: Option<&str>,
    controller: super::bluez_manager::BluetoothAdapterState,
    devices: &[super::bluez_manager::BluetoothDeviceInfo],
    witnesses: &[super::bluez_manager::BtDeviceWitness],
) -> Result<super::bluez_manager::BtDeviceWitness, BtQuickIssue> {
    if !controller.powered || controller.is_blocked() { return Err(BtQuickIssue::Unavailable); }
    let candidate = if let Some(mac) = explicit_mac {
        devices.iter().find(|d| d.mac == mac && d.paired).ok_or(BtQuickIssue::TargetChanged)?
    } else {
        devices.iter().find(|d| d.paired && !d.connected).ok_or(BtQuickIssue::NoCandidate)?
    };
    if devices.iter().filter(|d| d.mac.eq_ignore_ascii_case(&candidate.mac)).count() != 1 {
        return Err(BtQuickIssue::TargetChanged);
    }
    let path = format!("/org/bluez/{adapter}/dev_{}", candidate.mac.replace(':', "_"));
    let mut matches = witnesses.iter().filter(|w|
        w.mac.eq_ignore_ascii_case(&candidate.mac) || w.path == path);
    let witness = matches.next().ok_or(BtQuickIssue::TargetChanged)?;
    if matches.next().is_some() || witness.adapter != adapter || witness.path != path
        || witness.mac != candidate.mac || !witness.paired || witness.connected != candidate.connected
        || witness.owner.is_empty() || witness.adapter_address.is_empty()
    {
        return Err(BtQuickIssue::TargetChanged);
    }
    Ok(witness.clone())
}

impl State {
    fn quick_connect_live(&self, id: u64) -> bool {
        self.bt_quick_pending == Some(id) && !self.shutdown && !self.unavailable && self.current()
    }

    fn cutover_quick_bluetooth(&mut self, now: Instant) {
        // Retire even an old allocated worker that has not captured yet.
        self.network_generation = self.network_generation.saturating_add(1);
        self.bluetooth_cutover = Some(NetworkObservation { generation: self.network_generation, at: now });
        self.bluetooth_live.revoke(false);
        self.bluetooth_observation = None;
        self.report.health.clear_bluetooth(BluetoothPower::Unknown);
    }

    fn admit_bt_quick(&mut self, now: Instant) -> Option<u64> {
        if self.bt_quick_worker.is_some() || self.active.radio.is_some() || self.queued.radio.is_some()
            || self.shutdown || self.unavailable || !self.current()
        { return None; }
        let id = NEXT_BT_QUICK_ID.fetch_add(1, Ordering::Relaxed);
        self.bt_quick_pending = Some(id);
        self.bt_quick_worker = Some(id);
        self.cutover_quick_bluetooth(now);
        Some(id)
    }

    fn finish_bt_quick(&mut self, id: u64, result: Result<(), BtQuickIssue>, now: Instant) -> bool {
        if self.bt_quick_worker != Some(id) { return false; }
        let accepted = self.quick_connect_live(id);
        self.bt_quick_worker = None;
        if self.bt_quick_pending == Some(id) { self.bt_quick_pending = None; }
        if self.shutdown || self.unavailable || !self.current() { return false; }
        if accepted { self.bt_quick_issue = result.err(); }
        // Even on a retired visit request a fresh inventory; never publish its
        // old action outcome. This worker no longer owns the physical lane.
        self.cutover_quick_bluetooth(now);
        // Fresh inventory is useful even on error, but cannot clear that error.
        self.queued.read_radios = true;
        self.queued.read_sysfs = true;
        self.queue_health_live(now);
        true
    }

    fn queue_snapshot_sysfs(
        &mut self,
        want_audio: bool,
        was_saver: bool,
        actual: SnapshotDemand,
        now: Instant,
    ) {
        if was_saver && actual == SnapshotDemand::Visible {
            // Retire any in-flight slow sysfs light read from low-power saver
            // mode so a late dimmed sample cannot jump the restored display
            // value, and schedule one fresh post-saver readback.
            self.light_gen = self.light_gen.wrapping_add(1);
            if !self.has_light_work() {
                self.queued.read_sysfs = true;
            }
        }
        if actual != SnapshotDemand::PaintedSaver
            || self.refresh.last.is_none()
            || self.report.light.is_none()
            || self.network_recheck_at.is_some()
            || self.light_retry.is_some()
        {
            self.queue_sysfs_snapshot(want_audio, now);
        }
    }

    fn queue_sysfs_snapshot(&mut self, want_audio: bool, now: Instant) {
        if self.active.read_sysfs {
            return;
        }
        // QAM needs a first brightness value independently of the health refresh
        // deadline. Avoid repaint -> read -> repaint loops on machines without a panel.
        let eager = want_audio && self.report.light.is_none()
            && self.eager_light_at.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(4));
        let health_due = self.refresh.due(now)
            || !self.health_live_enabled && self.health_observation.is_some_and(|stamp| !stamp.fresh(now));
        let radio_recheck = self.network_recheck_at.is_some_and(|at| now >= at);
        if eager || health_due || radio_recheck || self.light_retry.is_some_and(|at| now >= at) {
            if eager {
                self.eager_light_at = Some(now);
            }
            self.queued.read_sysfs = true;
            self.network_recheck_at = None;
            self.light_retry = None;
        }
    }

    fn queue_radio_snapshot(&mut self, want_audio: bool, now: Instant) {
        let cadence = if want_audio { RADIO_FRESH_WINDOW } else { NETWORK_OBSERVATION_VALID };
        if ![&self.queued, &self.active].iter().any(|job| job.read_radios || job.radio.is_some() || job.wifi.is_some())
            && self.radios_at.is_none_or(|at| now.saturating_duration_since(at) >= cadence)
        {
            self.queued.read_radios = true;
        }
    }

    fn wifi_join_gate(&mut self) -> Result<(), &'static str> {
        let (health, radios) = self.network_readback(Instant::now());
        if radios.ssh_active && (health.wifi == Wifi::Connected
            || self.report.wifi.as_ref().is_some_and(|w| w.detail.is_some()
                || w.saved.iter().any(|p| p.active) || w.networks.iter().any(|n| n.in_use)))
        {
            self.report.radio_error = RadioError::SshSessionActive;
            return Err("Blocked while an SSH session is active");
        }
        if self.active.wifi.is_some() || self.queued.wifi.is_some()
            || [&self.active, &self.queued].iter().any(|job| job.radio.is_some())
        {
            return Err("Another Wi-Fi change is pending.");
        }
        if self.unavailable || self.shutdown || !self.current()
            || radios.wifi != RadioState::On || radios.airplane_mode == RadioState::On
        {
            return Err("Unavailable");
        }
        Ok(())
    }

    fn queue_wifi_join(&mut self, request: WifiRequest) -> u64 {
        let ticket = NEXT_WIFI_JOIN_ID.fetch_add(1, Ordering::Relaxed);
        self.report.wifi_status = None;
        self.report.wifi_join_reply = None;
        self.queued.wifi = Some(request);
        self.queued.wifi_join_ticket = Some(ticket);
        self.queued.read_sysfs = true;
        ticket
    }

    fn admit_hidden_wifi(
        &mut self, ssid: String, psk: Option<String>, security: WifiSecurity,
    ) -> Result<u64, &'static str> {
        validate_wifi_ssid(&ssid)?;
        self.wifi_join_gate()?;
        Ok(self.queue_wifi_join(WifiRequest::Connect { ssid, psk, security, hidden: true }))
    }

    fn saved_retry_matches(&self, ticket: u64, ap: &WifiAp, now: Instant) -> bool {
        self.report.wifi_join_reply.as_ref().is_some_and(|reply| reply.ticket == ticket
            && reply.fresh(now) && reply.saved_retry.as_ref().is_some_and(|original|
                original.device == ap.device && original.bssid.eq_ignore_ascii_case(&ap.bssid)
                && original.ssid == ap.ssid && original.security == ap.security
                && original.saved_uuid == ap.saved_uuid
                && self.report.wifi.as_ref().is_some_and(|scan| original.saved_retry_matches(scan))))
    }

    fn wifi_mutating(&self) -> bool {
        [&self.queued, &self.active].into_iter().any(|job|
            job.radio.is_some_and(RadioRequest::affects_wifi)
                || job.wifi.as_ref().is_some_and(WifiRequest::changes_association))
    }

    fn wifi_live_wakeup(&self, now: Instant) -> Option<Duration> {
        (self.wifi_live_enabled && !self.wifi_live_queued && self.wifi_live_active.is_none()
            && !self.wifi_mutating()).then(|| {
            // A due boundary crossed between scheduling and publication is
            // an immediate scheduling opportunity, not a discarded timer.
            self.wifi_attempt_at.map_or(Duration::ZERO,
                |at| (at + WIFI_LINK_RECHECK).saturating_duration_since(now))
        })
    }

    fn wifi_live_due(&self, now: Instant) -> bool {
        self.wifi_live_wakeup(now) == Some(Duration::ZERO)
    }

    fn queue_wifi_live(&mut self, now: Instant) {
        if self.wifi_live_due(now) { self.wifi_live_queued = true; }
    }

    fn queue_forced_wifi_live(&mut self, now: Instant) {
        if !self.wifi_live_queued && self.wifi_live_active.is_none() && !self.wifi_mutating() {
            self.wifi_attempt_at = None;
            self.queue_wifi_live(now);
        }
    }

    fn queue_snapshot_wifi(&mut self, demand: SnapshotDemand, now: Instant) -> SnapshotDemand {
        let cached = demand == SnapshotDemand::PaintedSaver
            && self.health_live_enabled && self.wifi_live_enabled
            && self.current() && !self.shutdown && !self.unavailable
            && self.battery_observation.is_some_and(|stamp|now.checked_duration_since(stamp.at)
                .is_some_and(|age|age<NETWORK_OBSERVATION_VALID))
            && self.report.health.battery.permits_saver_link_cache()
            && [&self.queued,&self.active,&self.active_fast].iter().all(|job|job.passive_read())
            && self.network_recheck_at.is_none();
        if cached {
            // Do not cancel, restamp, or replace any already queued/active
            // link read; it may be an explicit forced read. Only this call's
            // periodic demand and next periodic deadline are omitted.
            self.saver_link_cached = true;
            SnapshotDemand::PaintedSaver
        } else {
            if std::mem::take(&mut self.saver_link_cached) {
                // A young pre-cover observation does not defer the wake
                // refresh. An in-flight ticket retains ownership; the next
                // normal pass after its completion can queue one new read.
                self.wifi_attempt_at = None;
            }
            self.queue_wifi_live(now);
            SnapshotDemand::Visible
        }
    }

    fn snapshot_wifi_wakeup(&self, demand:SnapshotDemand, now:Instant)->Option<Duration> {
        (demand==SnapshotDemand::Visible).then(||self.wifi_live_wakeup(now)).flatten()
    }

    fn has_wifi_live_work(&self) -> bool {
        self.wifi_live_queued && self.wifi_live_active.is_none() && !self.wifi_mutating()
    }

    fn next_wifi_live(&mut self, now: Instant) -> NetworkObservation {
        debug_assert!(self.has_wifi_live_work());
        self.wifi_live_queued = false;
        self.network_generation = self.network_generation.saturating_add(1);
        let ticket = NetworkObservation { generation: self.network_generation, at: now };
        self.wifi_attempt_at = Some(now);
        self.wifi_live_active = Some(ticket);
        ticket
    }

    fn wifi_live_current(&self, ticket: NetworkObservation) -> bool {
        !self.shutdown && self.current() && self.wifi_live_active == Some(ticket)
            && !self.wifi_mutating()
            && self.wifi_cutover.is_none_or(|edge| ticket.follows(edge))
    }

    fn merge_wifi_sample(&mut self, next: NetworkObservation, wifi: Wifi,
        details: super::telemetry::WifiDetails, now: Instant)
    {
        if self.wifi_seen.is_some_and(|old| !next.supersedes(old))
            || self.wifi_cutover.is_some_and(|edge| !next.follows(edge)) {
            return;
        }
        self.wifi_seen = Some(next);
        // A failed attempt has no new evidence. Keep only an independently
        // still-fresh sample, never renew its clock or resurrect a stale one.
        if next.wifi_fresh(now) && wifi != Wifi::Unknown {
            self.wifi_observation = Some(next);
            self.report.health.wifi = wifi;
            self.report.health.wifi_details = details;
        } else if self.wifi_observation.is_none_or(|old| !old.wifi_fresh(now)
            || self.wifi_cutover.is_some_and(|edge| !old.follows(edge))) {
            self.wifi_observation = None;
            self.report.health.clear_wifi(Wifi::Unknown);
        }
    }

    fn retire_changed_wifi(&mut self, old: &Health, now: Instant, passive: bool) {
        let (health, _) = self.network_readback(now);
        let changed = health.wifi == Wifi::Connected
            && (old.wifi != Wifi::Connected || old.wifi_details.ssid != health.wifi_details.ssid);
        if health.wifi != Wifi::Connected || changed {
            if old.wifi == Wifi::Connected || changed {
                self.retire_wifi_route_publication(now);
            }
            self.invalidate_wifi_association();
            self.queued.read_wifi = changed;
            if passive && health.wifi != Wifi::Connected {
                self.report.wifi_status = None;
            }
        }
    }

    fn complete_wifi_live(&mut self, ticket: NetworkObservation,
        wifi: Wifi, details: super::telemetry::WifiDetails, now: Instant)
    {
        let accepted = self.wifi_live_current(ticket);
        if self.wifi_live_active != Some(ticket) { return; }
        self.wifi_live_active = None;
        if !accepted { return; }
        let (old, _) = self.network_readback(now);
        let (wifi, details) = if now.saturating_duration_since(ticket.at) > WIFI_LINK_BUDGET {
            (Wifi::Unknown, super::telemetry::WifiDetails::default())
        } else { (wifi, details) };
        self.merge_wifi_sample(ticket, wifi, details, now);
        self.retire_changed_wifi(&old, now, false);
    }

    fn bluetooth_mutating(&self) -> bool {
        self.bt_quick_worker.is_some() ||
        [self.queued.radio, self.active.radio].into_iter().flatten().any(RadioRequest::affects_bluetooth)
    }

    fn live_health(&self, kind: LiveHealthKind) -> &LiveHealthRead {
        match kind { LiveHealthKind::Battery => &self.battery_live, LiveHealthKind::Bluetooth => &self.bluetooth_live }
    }

    fn live_health_mut(&mut self, kind: LiveHealthKind) -> &mut LiveHealthRead {
        match kind { LiveHealthKind::Battery => &mut self.battery_live, LiveHealthKind::Bluetooth => &mut self.bluetooth_live }
    }

    fn queue_health_live(&mut self, now: Instant) {
        if !self.health_live_enabled { return; }
        self.battery_live.queue(now);
        if !self.bluetooth_mutating() { self.bluetooth_live.queue(now); }
    }

    fn has_health_live_work(&self, kind: LiveHealthKind) -> bool {
        self.health_live_enabled && self.live_health(kind).queued
            && self.live_health(kind).active.is_none()
            && (kind == LiveHealthKind::Battery || !self.bluetooth_mutating())
    }

    fn health_live_pending(&self) -> bool {
        self.battery_live.pending() || self.bluetooth_live.pending()
    }

    fn next_health_live(&mut self, kind: LiveHealthKind, now: Instant) -> NetworkObservation {
        debug_assert!(self.has_health_live_work(kind));
        self.network_generation = self.network_generation.saturating_add(1);
        let ticket = NetworkObservation { generation: self.network_generation, at: now };
        let read = self.live_health_mut(kind);
        read.queued = false;
        read.active = Some(ticket);
        ticket
    }

    fn health_live_current(&self, kind: LiveHealthKind, ticket: NetworkObservation) -> bool {
        !self.shutdown && self.current() && self.health_live_enabled
            && self.live_health(kind).active == Some(ticket)
            && (kind == LiveHealthKind::Battery || (!self.bluetooth_mutating()
                && self.bluetooth_cutover.is_none_or(|edge| ticket.follows(edge))))
    }

    fn complete_health_live(&mut self, kind: LiveHealthKind, ticket: NetworkObservation,
        sample: LiveHealthSample, now: Instant)
    {
        let accepted = self.health_live_current(kind, ticket);
        if self.live_health(kind).active != Some(ticket) { return; }
        self.live_health_mut(kind).active = None;
        if !accepted { return; }
        let timely = now.checked_duration_since(ticket.at).is_some_and(|age| age <= LIVE_HEALTH_BUDGET);
        let incomplete = match (kind, sample) {
            (LiveHealthKind::Battery, LiveHealthSample::Battery(battery)) => {
                let battery = if timely { battery } else { Battery::Unknown };
                if self.battery_observation.is_none_or(|old| ticket.supersedes(old)) {
                    self.battery_observation = Some(ticket);
                    self.report.health.battery = battery;
                    super::telemetry::publish_battery_readback(ticket.at, battery);
                }
                matches!(battery, Battery::Unknown | Battery::Present { percent: None, .. }
                    | Battery::Present { charge: super::telemetry::Charge::Unknown, .. })
            }
            (LiveHealthKind::Bluetooth, LiveHealthSample::Bluetooth(bt)) => {
                let bt = if timely { bt } else { super::telemetry::Bluetooth::default() };
                let unknown = bt.power == BluetoothPower::Unknown;
                if self.bluetooth_observation.is_none_or(|old| ticket.supersedes(old)) {
                    self.bluetooth_observation = Some(ticket);
                    self.report.health.bluetooth = bt;
                }
                unknown
            }
            _ => true,
        };
        self.live_health_mut(kind).finish(ticket, now, incomplete);
    }

    /// Project both consumers from the same evidence. An explicit negative
    /// from the same cycle wins a conflict; an older cycle never overrides
    /// newer health. A radio bit is not a new association/connected device.
    fn network_readback(&self, now: Instant) -> (Health, Radios) {
        let health_stamp = self.bluetooth_observation.filter(|stamp| stamp.fresh(now));
        let radio_stamp = self.radio_observation.filter(|stamp| stamp.fresh(now));
        let wifi_stamp = self.wifi_observation.filter(|stamp| stamp.wifi_fresh(now));
        let wifi_radio_stamp = self.radio_observation.filter(|stamp| stamp.wifi_fresh(now));
        let wifi_fixture = cfg!(test) && self.health_observation.is_none()
            && self.wifi_seen.is_none() && self.wifi_observation.is_none();
        let health_fresh = health_stamp.is_some() || cfg!(test) && !self.health_live_enabled
            && self.health_observation.is_none() && self.bluetooth_observation.is_none();
        let raw = self.report.radios.unwrap_or_default();
        let radio_fresh = radio_stamp.is_some() || cfg!(test) && self.radio_observation.is_none();
        let mut radios = if radio_fresh { raw } else { Radios { ssh_active: raw.ssh_active, ..Radios::default() } };
        let mut health = self.report.health.clone();
        let health_can_follow = |cutover: Option<NetworkObservation>| {
            health_fresh && cutover.is_none_or(|edge| health_stamp.is_some_and(|seen| seen.follows(edge)))
        };
        if wifi_radio_stamp.is_none() && !(cfg!(test) && self.radio_observation.is_none()) {
            radios.wifi = RadioState::Unknown;
        }
        if !(wifi_stamp.is_some() || wifi_fixture)
            || self.wifi_cutover.is_some_and(|edge| !wifi_stamp.is_some_and(|seen| seen.follows(edge))) {
            health.clear_wifi(Wifi::Unknown);
        }
        if !health_can_follow(self.bluetooth_cutover) {
            health.clear_bluetooth(BluetoothPower::Unknown);
        }
        let older_radios = match (radio_stamp, health_stamp) {
            (Some(r), Some(h)) => h.generation > r.generation,
            _ => false,
        };
        let older_wifi_radios = wifi_stamp.zip(wifi_radio_stamp)
            .is_some_and(|(h, r)| h.generation > r.generation);
        let health_wifi = observed_wifi_power(health.wifi);
        let health_bt = observed_bluetooth_power(health.bluetooth.power);
        let prefer_health = |radio, sampled, older| {
            if older {
                sampled
            } else if radio == RadioState::Unavailable
                || radio == RadioState::Off && sampled != RadioState::Unavailable
                || sampled == RadioState::Unknown
            {
                radio
            } else {
                sampled
            }
        };
        radios.wifi = if older_wifi_radios && health.wifi == Wifi::Disconnected && radios.wifi == RadioState::On {
            // Link-down is authoritative; an independent, still-fresh power
            // read may still prove the switch is on, never that it is online.
            RadioState::On
        } else {
            prefer_health(radios.wifi, health_wifi, older_wifi_radios)
        };
        radios.bluetooth = prefer_health(radios.bluetooth, health_bt, older_radios);
        match radios.wifi {
            RadioState::Off if health.wifi != Wifi::Blocked => health.clear_wifi(Wifi::Blocked),
            RadioState::Unavailable if health.wifi != Wifi::Unavailable => health.clear_wifi(Wifi::Unavailable),
            _ => {}
        }
        match radios.bluetooth {
            RadioState::Off => health.clear_bluetooth(BluetoothPower::Off),
            RadioState::Unavailable => health.clear_bluetooth(BluetoothPower::Unavailable),
            RadioState::On if health.bluetooth.power != BluetoothPower::On => {
                health.clear_bluetooth(BluetoothPower::On);
            }
            _ => {}
        }
        if radios.wifi == RadioState::On || radios.bluetooth == RadioState::On {
            radios.airplane_mode = RadioState::Off;
            health.wifi_details.airplane_mode = false;
        } else if older_radios {
            radios.airplane_mode = if health.wifi_details.airplane_mode { RadioState::On } else { RadioState::Unknown };
        }
        (health, radios)
    }

    // No task already in flight on this side of a known association edge
    // can later restore a previous group. Health is separate, and its newer
    // same-name observations do not invalidate a still-fresh route.
    fn retire_wifi_route_publication(&mut self, now: Instant) {
        let generation = self.network_generation
            .max(self.wifi_seen.map_or(0, |stamp| stamp.generation))
            .max(self.radio_observation.map_or(0, |stamp| stamp.generation))
            .max(self.wifi_route_floor.map_or(0, |stamp| stamp.generation));
        let at = self.wifi_route_floor.map_or(now, |stamp| stamp.at.max(now));
        self.wifi_route_floor = Some(NetworkObservation { generation, at });
    }

    fn retire_network_details_on_wake(&mut self, now: Instant) {
        self.retire_wifi_route_publication(now);
        self.network_details_wake_floor = self.wifi_route_floor;
    }

    fn merge_scoped_wifi_route(&mut self, job: &Job, report: &mut Report, now: Instant) {
        if report.network_generation != job.network_generation { return; }
        let candidate = report.wifi_route_details.take()
            .filter(|(_, stamp)| stamp.generation == job.network_generation);
        // A failed current attempt is also a receipt: it permanently
        // retires old route/address/DNS evidence. Never stamp a success
        // with completion time or let an obsolete failure renew a throttle.
        let sampled = candidate.as_ref().map(|(_, stamp)| stamp.at)
            .or_else(|| report.wifi.as_ref()
                .and_then(|wifi| wifi.scoped_details.as_ref().map(|(_, at)| *at)))
            .or(report.wifi_read_finished);
        let attempt = NetworkObservation { generation: job.network_generation,
            at: sampled.unwrap_or(now) };
        if self.wifi_route_floor.is_some_and(|floor| !attempt.new_detail_after(floor))
            || self.network_details_wake_floor.is_some_and(|floor| !attempt.new_detail_after(floor))
            || self.wifi_cutover.is_some_and(|edge| !attempt.follows(edge))
            || self.report.wifi_route_details.as_ref().is_some_and(|(_, old)| !attempt.supersedes(*old)) {
            return;
        }
        self.wifi_route_floor = Some(attempt);
        self.network_details_at = sampled;
        self.report.wifi_route_details = candidate;
    }

    fn invalidate_wifi_association(&mut self) {
        self.wifi_disconnect_lease = None;
        self.report.wifi_route_details = None;
        if let Some(wifi) = &mut self.report.wifi {
            wifi.detail = None;
            wifi.scoped_details = None;
            for profile in &mut wifi.saved { profile.active = false; }
            for access_point in &mut wifi.networks { access_point.in_use = false; }
        }
        self.network_details_at = None;
    }

    fn merge_network(&mut self, job: &Job, report: &mut Report, now: Instant) {
        let fixture = cfg!(test) && report.network_generation == 0;
        if !fixture && report.network_generation != job.network_generation {
            return;
        }
        let stamp = |at| NetworkObservation { generation: job.network_generation, at };
        let health_at = (job.read_sysfs && !job.independent_health).then(|| report.health_sampled_at.or(fixture.then_some(now))).flatten();
        let radio_at = (job.read_radios || job.radio.is_some() || job.wifi.is_some())
            .then(|| report.radio_sampled_at.or(fixture.then_some(now))).flatten()
            .filter(|_| report.radios.is_some());
        let new_radio = radio_at.map(stamp)
            .filter(|next| self.radio_observation.is_none_or(|old| next.supersedes(old)));
        let new_health = health_at.map(stamp)
            .filter(|next| self.health_observation.is_none_or(|old| next.supersedes(old)));
        if job.read_radios || job.radio.is_some() {
            // Use the same time base as expiry so a visible frame at exactly
            // 15s can queue its one new read. An unanswered attempt still throttles.
            let attempted = radio_at.unwrap_or(now);
            self.radios_at = Some(self.radios_at.map_or(attempted, |prior| prior.max(attempted)));
        }
        if new_radio.is_none() && new_health.is_none() {
            return;
        }
        let (old_health, old_radios) = self.network_readback(now);
        if let Some(next) = new_radio {
            let radios = report.radios.expect("observed radios");
            let wifi_changed = job.radio.is_some_and(RadioRequest::affects_wifi)
                || radios.wifi != old_radios.wifi || radios.wifi != RadioState::On;
            let bt_changed = job.radio.is_some_and(RadioRequest::affects_bluetooth)
                || radios.bluetooth != old_radios.bluetooth || radios.bluetooth != RadioState::On;
            // A late read cannot revoke a newer health observation. Cutovers
            // otherwise permanently retire earlier link or device evidence.
            if self.wifi_observation.is_none_or(|wifi| next.generation >= wifi.generation) && wifi_changed {
                self.wifi_cutover = Some(next);
            }
            if self.bluetooth_observation.is_none_or(|health| next.generation >= health.generation)
                && self.bluetooth_cutover.is_none_or(|old| next.supersedes(old)) && bt_changed {
                self.bluetooth_cutover = Some(next);
            }
            self.report.radios = Some(radios);
            self.radio_observation = Some(next);
        }
        let combined_incomplete = report.health.incomplete();
        if let Some(next) = new_health {
            let health = std::mem::take(&mut report.health);
            if self.battery_observation.is_none_or(|old| next.supersedes(old)) {
                let battery = if next.fresh(now) { health.battery } else { Battery::Unknown };
                self.report.health.battery = battery;
                self.battery_observation = Some(next);
                super::telemetry::publish_battery_readback(next.at, battery);
            }
            if !self.bluetooth_mutating() && self.bluetooth_observation.is_none_or(|old| next.supersedes(old))
                && self.bluetooth_cutover.is_none_or(|edge| next.follows(edge)) {
                self.report.health.bluetooth = health.bluetooth;
                self.bluetooth_observation = Some(next);
            }
            self.merge_wifi_sample(next, health.wifi, health.wifi_details, now);
            self.health_observation = Some(next);
        }
        if let Some(radios) = self.report.radios {
            // Permanently retire contradictory positives from this cycle.
            // The radio timestamp can expire before a later health timestamp;
            // that must not make the rejected association/device reappear.
            if self.radio_observation.zip(self.wifi_observation)
                .is_some_and(|(r, h)| r.generation == h.generation)
                && matches!(radios.wifi, RadioState::Off | RadioState::Unavailable)
                && matches!(self.report.health.wifi, Wifi::Connected | Wifi::Connecting)
            {
                self.report.health.clear_wifi(Wifi::Unknown);
                self.wifi_observation = None;
            }
            if self.radio_observation.zip(self.bluetooth_observation)
                .is_some_and(|(r, h)| r.generation == h.generation)
                && matches!(radios.bluetooth, RadioState::Off | RadioState::Unavailable)
                && self.report.health.bluetooth.power == BluetoothPower::On
            {
                self.report.health.clear_bluetooth(BluetoothPower::Unknown);
            }
        }
        self.retire_changed_wifi(&old_health, now, job.wifi.is_none());
        if job.radio.is_some() && new_health.is_none() && new_radio.is_some() {
            // Let the explicit RF readback publish now, then get one
            // deferred health observation. Never queue a radio write.
            self.network_recheck_at = Some(now + NETWORK_RECHECK_DELAY);
        }
        if new_health.is_some() {
            self.refresh.finish(now, combined_incomplete);
        }
    }

    fn live_audio_prefs(&mut self) -> AudioUiPrefs {
        #[cfg(test)]
        if let Some(ov) = self.audio_prefs_override {
            return ov.sanitized();
        }
        #[cfg(not(test))]
        {
            self.audio_prefs_cache
                .get_or_insert_with(AudioPrefsCache::for_default_path)
                .refresh()
        }
        #[cfg(test)]
        {
            if let Some(cache) = self.audio_prefs_cache.as_mut() {
                cache.refresh()
            } else {
                AudioUiPrefs::default()
            }
        }
    }

    // The monitor publishes before the UI can consume the action. Never
    // renew the stamp in the worker or attach a new stamp to queued work.
    fn current(&self) -> bool {
        self.resume.as_ref().is_none_or(|(input, stamp)| input.accepts(*stamp))
    }

    fn running(&self) -> bool {
        !self.shutdown && !self.active.empty() && self.current()
    }

    fn running_fast(&self) -> bool {
        !self.shutdown && !self.active_fast.empty() && self.current()
    }

    fn has_fast_work(&self) -> bool {
        self.queued.read_clock
            || self.queued.read_levels
            || self.queued.light.is_some()
            || self.queued.audio.is_some()
            || self.queued.mixer.is_some()
    }

    fn has_slow_work(&self) -> bool {
        self.queued.read_mono_output.is_some() || self.queued.read_sysfs
            || self.queued.read_audio
            || self.queued.read_radios
            || self.queued.read_mixer
            || self.queued.read_wifi
            || self.queued.read_ethernet
            || self.queued.read_default_interfaces
            || self.queued.read_ambient.is_some()
            || self.queued.radio.is_some()
            || self.queued.wifi.is_some()
    }

    fn next(&mut self) -> Job {
        // Publish a changed minute before any potentially slow I/O.
        // The remaining job keeps its original age and its repaint subscribers.
        self.active = if std::mem::take(&mut self.queued.read_clock) {
            Job { read_clock: true, ..Job::default() }
        } else if std::mem::take(&mut self.queued.read_levels) {
            // Publish drawer readback separately, never after another queued operation.
            Job { read_levels: true, ..Job::default() }
        } else {
            std::mem::take(&mut self.queued)
        };
        self.network_generation = self.network_generation.saturating_add(1);
        self.active.network_generation = self.network_generation;
        self.active.independent_health = self.health_live_enabled;
        self.active.bind_mixer_visit(self.qam_audio_owner.as_ref(), self.qam_mixer_probe_targets.as_ref());
        self.active.clone()
    }

    fn next_fast(&mut self) -> Job {
        self.active_fast = if std::mem::take(&mut self.queued.read_clock) {
            Job { read_clock: true, ..Job::default() }
        } else if std::mem::take(&mut self.queued.read_levels) {
            // Publish drawer readback separately, never after another queued operation.
            Job { read_levels: true, ..Job::default() }
        } else {
            let job = Job {
                audio: self.queued.audio.take(),
                audio_hotplug_lease: self.queued.audio_hotplug_lease.take(),
                light: self.queued.light.take(),
                light_seen_raw: self.queued.light_seen_raw.take(),
                adaptive_light: self.queued.adaptive_light.take(),
                mixer: self.queued.mixer.take(),
                qam_mixer_ticket: self.queued.qam_mixer_ticket.take(),
                track_route_lease: self.queued.track_route_lease.take(),
                require_muted: std::mem::take(&mut self.queued.require_muted),
                audio_queued_at: self.queued.audio_queued_at.take(),
                light_queued_at: self.queued.light_queued_at.take(),
                mixer_queued_at: self.queued.mixer_queued_at.take(),
                queued_at: self.queued.queued_at,
                ..Job::default()
            };
            if self.queued.empty() {
                self.queued.queued_at = None;
            }
            job
        };
        self.active_fast.clone()
    }

    fn queue_ethernet_details(&mut self, opened: Option<Instant>, now: Instant) {
        if self.unavailable || self.active.read_ethernet || self.queued.read_ethernet { return; }
        let sampled = self.report.ethernet_readback.as_ref().map(|(_, stamp)| stamp.at);
        let previsit = opened.is_some_and(|visit| sampled.is_none_or(|at| at <= visit));
        if previsit && self.ethernet_visit_attempt.is_some_and(|(visit, at)|
            Some(visit) == opened && now.saturating_duration_since(at) < ETHERNET_RECHECK) { return; }
        if previsit || sampled.is_none_or(|at| now.saturating_duration_since(at) >= ETHERNET_RECHECK) {
            if let Some(visit) = opened { self.ethernet_visit_attempt = Some((visit, now)); }
            self.queued.read_ethernet = true;
        }
    }

    fn next_slow(&mut self) -> (Job, u64, u64) {
        let mono = self.queued.read_mono_output.take();
        let settings_output = self.queued.read_settings_output && self.queued.read_audio;
        let settings_mixer = self.queued.read_settings_mixer && self.queued.read_mixer;
        // Only the Settings audio reads may be extracted. Explicit slow
        // Wi-Fi/radio jobs keep their original batch/priority; other passive
        // scans cannot keep an audio readback hostage behind their completion.
        let isolate = !self.settings_audio_yield
            && self.queued.radio.is_none() && self.queued.wifi.is_none()
            && (settings_output || settings_mixer || mono.is_some());
        let job = if isolate {
            Job {
                read_audio: settings_output && std::mem::take(&mut self.queued.read_audio),
                read_settings_output: settings_output && std::mem::take(&mut self.queued.read_settings_output),
                read_mixer: settings_mixer && std::mem::take(&mut self.queued.read_mixer),
                read_settings_mixer: settings_mixer && std::mem::take(&mut self.queued.read_settings_mixer),
                queued_at: self.queued.queued_at,
                ..Job::default()
            }
        } else { Job {
            radio: self.queued.radio.take(),
            qam_radio_id: self.queued.qam_radio_id.take(),
            wifi: self.queued.wifi.take(),
            wifi_join_ticket: self.queued.wifi_join_ticket.take(),
            read_audio: std::mem::take(&mut self.queued.read_audio),
            read_settings_output: std::mem::take(&mut self.queued.read_settings_output),
            read_radios: std::mem::take(&mut self.queued.read_radios),
            read_mixer: std::mem::take(&mut self.queued.read_mixer),
            read_settings_mixer: std::mem::take(&mut self.queued.read_settings_mixer),
            read_wifi: std::mem::take(&mut self.queued.read_wifi),
            read_ethernet: std::mem::take(&mut self.queued.read_ethernet),
            read_default_interfaces: std::mem::take(&mut self.queued.read_default_interfaces),
            read_ambient: self.queued.read_ambient.take(),
            ambient_permit:self.queued.ambient_permit.take(),
            radio_queued_at: self.queued.radio_queued_at.take(),
            wifi_queued_at: self.queued.wifi_queued_at.take(),
            read_sysfs: std::mem::take(&mut self.queued.read_sysfs),
            queued_at: self.queued.queued_at,
            ..Job::default()
        }};
        // Yield the next turn to the normal remaining queue, even if a new
        // Settings refresh arrived while the extracted one was in flight.
        self.settings_audio_yield = isolate && self.has_slow_work();
        if self.queued.empty() {
            self.queued.queued_at = None;
        }
        self.active = job;
        self.active.read_mono_output = mono;
        self.network_generation = self.network_generation.saturating_add(1);
        self.active.network_generation = self.network_generation;
        self.active.independent_health = self.health_live_enabled;
        self.active.bind_mixer_visit(self.qam_audio_owner.as_ref(), self.qam_mixer_probe_targets.as_ref());
        if self.active.read_audio && !self.active.read_settings_output
            && self.qam_audio_owner.as_ref().is_some_and(|(_, lease)| lease.load(Ordering::Acquire))
        {
            self.active.qam_pulse_invocation = Some(self.qam_invocation_generation);
            self.qam_pulse_attempt_at = Some(Instant::now());
        }
        (self.active.clone(), self.audio_gen, self.light_gen)
    }

    fn complete(&mut self, report: Report) {
        let job = std::mem::take(&mut self.active);
        self.complete_job(job, report, None);
    }

    fn complete_fast(&mut self, report: Report) {
        let job = std::mem::take(&mut self.active_fast);
        if job.read_levels || job.audio.is_some() {
            self.audio_gen = self.audio_gen.wrapping_add(1);
        }
        if job.read_levels || job.light.is_some() {
            self.light_gen = self.light_gen.wrapping_add(1);
        }
        let write = job.adaptive_light.clone();
        self.complete_job(job, report, None);
        if let Some(receipt) = self.held_ambient.take()
            && self.ambient.pending_matches(receipt.id)
        {
            let now = Instant::now();
            if !self.current() || self.shutdown || self.unavailable {
                self.retire_ambient();
            } else if !write.as_ref().is_some_and(|t| t.still_owned(self, now)) {
                // Explicit Off, manual override or owner/wake change cannot
                // resurrect the captured proof, even if the display returns.
                self.ambient.invalidate();
                self.adaptive.probe = None;
            } else {
                if self.ambient.adaptive_sample(now).is_none() {
                    self.revoke_adaptive();
                }
                self.publish_ambient(receipt);
            }
        }
    }

    fn publish_ambient(&mut self, receipt: AmbientReceipt) {
        let AmbientReceipt { id, at, received, sample, panel } = receipt;
        let source = sample.as_ref().ok().map(|s| s.source);
        self.ambient.complete(id, at, received, sample);
        let now = Instant::now();
        self.adaptive.probe = if self.manual_light_blocked() {
            None
        } else {
            source.zip(panel).and_then(|(source, panel)| {
                let (actual, sample, _) = self.ambient.adaptive_sample(now)?;
                (actual == source && sample.sampled_at == at
                    && self.adaptive.accepts_probe(source, sample.source_generation, &panel))
                    .then_some(adaptive::Probe { sampled: at, source, panel })
            })
        };
        if self.adaptive.probe.is_none() && self.adaptive.has_session() {
            self.revoke_adaptive();
        }
    }

    fn complete_slow(&mut self, report: Report, started_audio_gen: u64, started_light_gen: u64) {
        let job = std::mem::take(&mut self.active);
        self.complete_job(job, report, Some((started_audio_gen, started_light_gen)));
    }

    fn admit_radio(&mut self, req: RadioRequest, with_receipt: bool, now: Instant)
        -> Result<Option<u64>, RadioError>
    {
        if self.bt_quick_worker.is_some() || self.active.radio.is_some() || self.queued.radio.is_some()
            || with_receipt && matches!(req, RadioRequest::Wifi(_) | RadioRequest::Airplane(_))
                && (self.active.wifi.is_some() || self.queued.wifi.is_some())
        {
            return Err(RadioError::Unconfirmed);
        }
        let (_, radios) = self.network_readback(now);
        if req.disables_wifi() && radios.ssh_active {
            return Err(RadioError::SshSessionActive);
        }
        // UI health can prove connectivity but cannot replace the explicit
        // radio preflight required to admit a mutation.
        let explicit_is_current = self.radio_observation.is_some_and(|stamp| stamp.fresh(now))
            || cfg!(test) && self.radio_observation.is_none();
        if !explicit_is_current || !self.report.radios.is_some_and(|sample| req.current_state(&sample) == req.current_state(&radios)) {
            self.queue_radio_snapshot(true, now);
            return Err(RadioError::Unconfirmed);
        }
        match req.current_state(&radios) {
            RadioState::Unavailable => return Err(RadioError::Unavailable),
            RadioState::Unknown => return Err(RadioError::Unconfirmed),
            RadioState::On | RadioState::Off => {}
        }
        // A press captured against an opposite readback must not replay once
        // the target is already current. Legacy setters retain their contract.
        if with_receipt && req.satisfied_by(&radios) {
            return Err(RadioError::Unconfirmed);
        }
        self.queued.radio = Some(req);
        let id = with_receipt.then(|| NEXT_QAM_RADIO_ID.fetch_add(1, Ordering::Relaxed));
        self.queued.qam_radio_id = id;
        if let Some(id) = id {
            self.qam_radio_receipt = Some(QamRadioReceipt {
                id, deadline: now + RADIO_FRESH_WINDOW + RADIO_JOB_DEADLINE, result: Ok(None),
            });
        }
        Ok(id)
    }

    fn finish_qam_radio(&mut self, id: u64, result: Result<bool, RadioError>, now: Instant) {
        if let Some(receipt) = self.qam_radio_receipt.as_mut()
            .filter(|receipt| receipt.id == id && receipt.result == Ok(None))
        {
            receipt.result = if now >= receipt.deadline { Err(RadioError::Unconfirmed) } else { result.map(Some) };
        }
    }

    fn update_wifi_disconnect_lease(
        &mut self, sample: Option<(WifiDisconnectTarget, NetworkObservation)>, now: Instant,
    ) {
        let prior = self.wifi_disconnect_lease.take();
        self.wifi_disconnect_lease = sample
            .filter(|(_, seen)| self.wifi_cutover.is_none_or(|edge| seen.follows(edge)))
            .filter(|(target, _)| self.report.wifi.as_ref().and_then(|scan| scan.detail.as_ref())
                .is_some_and(|detail| detail.device == target.link.device))
            .map(|(target, observed)| {
                let same = prior.as_ref().filter(|old| old.fresh(now)
                    && old.target.same_write_target(&target) && observed.supersedes(old.observed));
                let id = same.map_or_else(|| NEXT_WIFI_DISCONNECT_ID.fetch_add(1, Ordering::Relaxed), |old| old.id);
                let details_epoch = target.read_only_peer.as_ref().map(|peer| {
                    same.filter(|old| old.target.read_only_peer.as_ref() == Some(peer))
                        .and_then(|old| old.details_epoch)
                        .unwrap_or_else(|| NEXT_WIFI_DETAILS_ASSOCIATION.fetch_add(1, Ordering::Relaxed))
                });
                WifiDisconnectLease { target, id, details_epoch, observed }
            }).filter(|lease| lease.fresh(now));
    }

    fn current_wifi_association(&self, now: Instant) -> Option<&WifiDisconnectLease> {
        if self.unavailable || self.shutdown || !self.current()
            || self.active.wifi.is_some() || self.queued.wifi.is_some()
            || self.active.radio.is_some() || self.queued.radio.is_some()
        {
            return None;
        }
        let (health, radios) = self.network_readback(now);
        if health.wifi != Wifi::Connected || radios.wifi != RadioState::On
            || radios.airplane_mode == RadioState::On
        {
            return None;
        }
        self.wifi_disconnect_lease.as_ref().filter(|lease| lease.fresh(now)
            && self.wifi_cutover.is_none_or(|edge| lease.observed.follows(edge)))
    }

    fn current_wifi_disconnect(&self, now: Instant) -> Option<&WifiDisconnectLease> {
        self.current_wifi_association(now).filter(|_| !self.network_readback(now).1.ssh_active)
    }

    fn connected_details_association(&self, now: Instant) -> Option<(String, u64)> {
        let lease = self.current_wifi_association(now)?;
        if self.network_details_wake_floor.is_some_and(|floor| !lease.observed.new_detail_after(floor)) {
            return None;
        }
        let scan = self.report.wifi.as_ref()?;
        let peer = lease.target.read_only_peer.as_deref()?;
        let device = scan.scan_device.as_ref()?;
        if device.name != lease.target.link.device || device.object != lease.target.link.device_path
            || !scan.exact_ap(peer).is_some_and(|row| row.in_use)
            || scan.networks.iter().filter(|row| row.in_use).count() != 1
        {
            return None;
        }
        Some((peer.to_owned(), lease.details_epoch?))
    }

    fn admit_wifi_disconnect(&mut self, seen: u64, now: Instant) -> bool {
        let Some(lease) = self.current_wifi_disconnect(now)
            .filter(|lease| lease.id == seen).cloned()
        else { return false };
        self.report.wifi_status = None;
        self.report.wifi_join_reply = None;
        self.queued.wifi = Some(WifiRequest::DisconnectAssociation(lease));
        self.queued.read_sysfs = true;
        true
    }

    fn retire_unverified_hotplug_route(&mut self) {
        // The existing guard's None path keeps only the last definitely seen
        // personal physical output, and revokes all of its old restore leases.
        let _ = self.unplug_guard.observe_active_output(None, false);
        for pending in [&self.active, &self.active_fast] {
            if let Some((lease, _)) = &pending.audio_hotplug_lease {
                lease.store(false, Ordering::Release);
            }
        }
        if let Some((lease, _)) = self.queued.audio_hotplug_lease.take() {
            lease.store(false, Ordering::Release);
            self.queued.audio = None;
            self.queued.audio_queued_at = None;
            self.queued.require_muted = false;
        }
    }

    fn complete_job(&mut self, job: Job, mut report: Report, started_gens: Option<(u64, u64)>) {
        if !self.current() {
            return;
        }
        if let Some(id) = job.qam_radio_id {
            let exact = report.qam_radio_result
                .filter(|(reply, _)| *reply == id && report.network_generation == job.network_generation)
                .map(|(_, result)| result)
                .unwrap_or(Err(RadioError::Unconfirmed));
            self.finish_qam_radio(id, exact, Instant::now());
        }
        if let Some(ticket) = job.read_ambient {
            let now = Instant::now();
            let (at, sample) = report.ambient.take()
                .filter(|(owner, _, _)| *owner == ticket)
                .map_or((now, Err(AmbientIssue::Stale)), |(_, at, sample)| (at, sample));
            let receipt = AmbientReceipt { id: ticket, at, received: now, sample,
                panel: report.adaptive_panel.take() };
            if self.ambient.pending_matches(ticket) {
                if self.active_fast.adaptive_light.as_ref().is_some_and(|write|
                    write.can_order_receipt(self, &receipt)) {
                    // One pending read per cache. Do not replace the write's sample
                    // or refresh its clock before its original readback settles.
                    self.held_ambient = Some(receipt);
                } else {
                    self.publish_ambient(receipt);
                }
            }
        }
        let prior_levels = self.level_fields();
        if job.read_sysfs && job.independent_health {
            // This is only the old light/maintenance scheduling marker; not
            // a battery, Bluetooth or Wi-Fi sample.
            self.refresh.finish(Instant::now(), false);
        }
        if job.wifi.as_ref().is_some_and(WifiRequest::changes_association) {
            // Completion, including failure or timeout, ends the pending UI but
            // must not resurrect pre-action association evidence. A health sample
            // from this very job is post-action (execute_job reads sysfs last).
            let at = report.health_sampled_at.or(report.radio_sampled_at).unwrap_or_else(Instant::now);
            self.wifi_cutover = Some(NetworkObservation { generation: job.network_generation, at });
            self.invalidate_wifi_association();
            if report.health_sampled_at.is_none() {
                self.network_recheck_at = Some(Instant::now() + NETWORK_RECHECK_DELAY);
            }
        }
        if job.wifi.is_some() || job.read_wifi {
            self.merge_scoped_wifi_route(&job,&mut report,Instant::now());
            if let Some(wifi) = report.wifi.take() {
                if matches!(job.wifi, Some(WifiRequest::Scan))
                    || !self.report.wifi.as_ref().is_some_and(|old| old.same_scan(&wifi))
                {
                    self.wifi_scan_epoch = self.wifi_scan_epoch.wrapping_add(1);
                }
                if let Some(reply) = self.report.wifi_join_reply.as_mut()
                    && reply.saved_retry.as_ref().is_some_and(|ap| !ap.saved_retry_matches(&wifi))
                {
                    // An AP/profile observed absent or replaced cannot regain
                    // authority from this previous failure if it later returns.
                    reply.saved_retry = None;
                }
                self.report.wifi = Some(wifi);
            }
            if job.read_wifi && report.network_generation == job.network_generation {
                self.update_wifi_disconnect_lease(report.wifi_disconnect_target.take()
                    .filter(|(_, stamp)| stamp.generation == job.network_generation), Instant::now());
            }
            if job.wifi.as_ref().is_some_and(WifiRequest::changes_association)
                && report.radio_error != RadioError::None
            {
                self.report.radio_error = report.radio_error;
            }
            if job.wifi_join_ticket.is_some() && report.network_generation == job.network_generation {
                self.report.wifi_join_reply = report.wifi_join_reply.take()
                    .filter(|reply| Some(reply.ticket) == job.wifi_join_ticket);
            }
            if report.wifi_status.is_some() {
                self.wifi_receipt_epoch = self.wifi_receipt_epoch.wrapping_add(1);
                self.report.wifi_status = report.wifi_status.take();
            }
        }
        if job.read_ethernet && report.network_generation == job.network_generation
            && let Some((received, stamp)) = report.ethernet_readback.take()
            && stamp.generation == job.network_generation
            && self.network_details_wake_floor.is_none_or(|floor| stamp.new_detail_after(floor))
            && self.report.ethernet_readback.as_ref()
                .is_none_or(|(_, old)| stamp.supersedes(*old))
        {
            self.report.ethernet_readback = Some((received, stamp));
        }
        self.merge_network(&job, &mut report, Instant::now());
        if job.read_default_interfaces && report.network_generation == job.network_generation
            && let Some((interfaces, stamp)) = report.default_route_interfaces.take()
            && stamp.generation == job.network_generation
            && self.network_details_wake_floor.is_none_or(|floor| stamp.new_detail_after(floor))
            && self.report.default_route_interfaces.as_ref()
                .is_none_or(|(_, previous)| stamp.supersedes(*previous))
        {
            // Keep the attempt even when no family was witnessed. A late
            // successful report must not resurrect a retired interface.
            self.report.default_route_interfaces = Some((interfaces, stamp));
        }
        let obsolete_qam = matches!(&job.audio, Some(Request::QamOutput { ticket, .. })
            if ticket.key.route != self.qam_route_generation
                || ticket.key.invocation != self.qam_invocation_generation
                || self.qam_output_receipt.as_ref().is_none_or(|pending| pending.key != ticket.key));
        if obsolete_qam {
            // A new route/invocation already owns the UI. Re-read separately:
            // this job may also carry independent backlight or mixer evidence.
            self.queued.read_audio = true;
        }
        // Even an obsolete output reply may have crossed the physical route.
        if job.changes_output_route() { self.retire_track_route(Instant::now()); }
        let revoked_hotplug = !job.hotplug_live();
        if revoked_hotplug {
            // A late automatic write/readback cannot replace the graph that
            // revoked it or retire a newer physical lease. Read afresh.
            self.queued.read_audio = true;
        }
        // Fast and slow workers can complete in either order. A late report
        // cannot roll back a newer default, levels, or endpoint proof. The
        // stamp describes the capture attempt, not when the lock was acquired.
        let superseded_audio = audio_mixer::route_change::superseded_output_observation(
            self.report.audio_route_sampled_at, report.audio_route_sampled_at,
        );
        if superseded_audio && job.audio.is_some() {
            // A write may already have crossed the backend boundary. Retire
            // only its matching receipt and read afresh; never replay it.
            self.queued.read_audio = true;
            if let Some(Request::QamOutput { ticket, .. }) = &job.audio
                && let Some(receipt) = &mut self.qam_output_receipt
                && receipt.key == ticket.key && receipt.outcome == QamOutputOutcome::Pending
            {
                receipt.outcome = QamOutputOutcome::Stale;
                receipt.observed_route = self.qam_route_generation;
            }
        }
        let stale_audio = obsolete_qam || revoked_hotplug || superseded_audio
            || started_gens.is_some_and(|(ag, _)| ag != self.audio_gen);
        if job.read_audio || job.read_levels || job.audio.is_some() {
            // A new ordinary output observation, including missing identity,
            // can disprove the private sample. Never update the reverse path:
            // Accessibility discovery is not evidence for any shared write.
            if !stale_audio { self.mono_demand.retire(); }
        } else if let Some(ticket) = job.read_mono_output {
            self.mono_demand.finish(ticket, if stale_audio { None } else { report.mono_output.take() }, Instant::now());
        }
        let stale_light = started_gens.is_some_and(|(_, lg)| {
            lg != self.light_gen || self.active_fast.light.is_some() || self.queued.light.is_some()
        });
        if (job.read_audio || job.read_levels || job.audio.is_some()) && !stale_audio {
            let had_audio = self.report.audio.is_some();
            let had_outputs = self.report.audio.as_ref().is_some_and(|a| !a.outputs.is_empty());
            // A held step can be queued against an optimistic level while
            // the earlier read/write is still in flight.
            let expected = match &job.audio {
                Some(Request::Levels { volume: Some(v), .. }) => Some(u16::from(*v)),
                _ => self.report.audio.as_ref().map(|a| a.volume),
            };
            let expected_muted = match &job.audio {
                Some(Request::Levels { mute: true, .. }) => Some(true),
                Some(Request::Unmute { .. }) => Some(false),
                _ => self.report.audio.as_ref().map(|a| a.muted),
            };
            let raw_audio_present = report.audio.is_some();
            let actual = reconcile_audio_snapshot(report.audio);
            let now = Instant::now();
            let finished = if let Some(Request::QamOutput { ticket, .. }) = &job.audio {
                Some((ticket.key.clone(), ticket.outcome(now, !report.audio_error, actual.as_ref())))
            } else {
                None
            };
            let track_inventory_changed = self.observe_track_output_inventory(actual.as_ref());
            let changed_settings_identity = self.report.settings_output.as_ref()
                .zip(report.settings_output.as_ref()).is_some_and(|(old,new)|
                    old.target!=new.target || old.port!=new.port);
            let same_route = self.report.audio.as_ref().zip(actual.as_ref())
                .is_some_and(|(old, new)| old.current == new.current && old.outputs == new.outputs)
                || (self.report.audio.is_none() && actual.is_none());
            // Separate from QAM route ownership: an observed port/serial/server
            // replacement retires the old Settings graph even if its legacy
            // Pulse target happens to reuse an index.
            if !same_route || changed_settings_identity {
                self.settings_output_generation=self.settings_output_generation.wrapping_add(1);
                self.qam_mic_absence_floor = Some(now);
            }
            let observed_qam = job.qam_pulse_invocation == Some(self.qam_invocation_generation)
                && self.qam_audio_owner.as_ref().is_some_and(|(_, lease)| lease.load(Ordering::Acquire));
            let qam = report.qam_pulse.take().filter(|proof| {
                proof.fresh(now) && proof.epoch == host::settings_output_epoch()
                    && actual.as_ref().is_some_and(|audio| audio.current.target == proof.current)
            });
            // Retire per-app track routes when a previously proved multi-device
            // QAM Pulse witness changes any sink/server/port identity or is lost,
            // even when legacy output indices stay unchanged.
            let qam_identity_invalidated = observed_qam && self.report.qam_pulse.as_ref().is_some_and(|old| {
                qam.as_ref().is_none_or(|new| !old.same_devices(new))
            });
            if track_inventory_changed || changed_settings_identity || qam_identity_invalidated {
                self.retire_track_route(now);
            }
            let changed_qam_identity = observed_qam && match (self.report.qam_pulse.as_ref(), qam.as_ref()) {
                (Some(old), Some(new)) => !old.same_identity(new),
                (None, None) => false,
                _ => true,
            };
            // Unauthenticated fast readback may refresh levels, never the
            // route witness. A visible route change retires it immediately.
            if observed_qam {
                self.report.qam_pulse = qam;
            } else if !same_route || job.audio.is_some() {
                self.report.qam_pulse = None;
            }
            if !same_route || changed_qam_identity {
                self.qam_route_generation = self.qam_route_generation.wrapping_add(1);
                for pending in [&self.queued, &self.active, &self.active_fast] {
                    if let Some(Request::QamOutput { ticket, .. }) = &pending.audio {
                        ticket.route.store(false, Ordering::Release);
                    }
                }
                if let Some(receipt) = &mut self.qam_output_receipt
                    && receipt.outcome == QamOutputOutcome::Pending
                {
                    receipt.outcome = QamOutputOutcome::Stale;
                    receipt.observed_route = self.qam_route_generation;
                }
            }
            if let Some((key, outcome)) = finished {
                self.qam_output_receipt = Some(QamOutputReceipt {
                    key, observed_route: self.qam_route_generation, outcome,
                });
            }
            self.report.audio = actual;
            if let Some(at) = report.audio_route_sampled_at {
                self.report.audio_route_sampled_at = Some(at);
            }
            // This proof belongs to the accepted read only. A newer fast or
            // ordinary observation without serial/port cannot inherit it.
            self.report.settings_output = report.settings_output.take().filter(|proof|
                self.report.audio.as_ref().is_some_and(|audio|audio.current.target==proof.managed));
            self.observe_nav_output_route();
            if job.read_settings_output && self.report.settings_output.is_none() {
                // A slow terminal failure is not a new observation. Keep
                // a short scheduling cooldown so that its unavailable state
                // can be shown even if the original queue age exceeded 2s.
                self.settings_output_attempt_at = Some(now);
            }
            if !same_route || changed_settings_identity || self.report.settings_output.is_none() {
                if let Some(old)=self.settings_output_lease.take(){old.retire();}
            }
            if self.report.settings_output.is_some() && self.settings_output_lease.is_none(){
                self.settings_output_lease=Some(SettingsOutputLease::new());
            }
            let inconsistent_audio = raw_audio_present && self.report.audio.is_none();
            // A disappearing route must revoke queued writes now. A later
            // preflight can see the same sink again after a hotplug cycle.
            let revoked = self.queued.audio.as_ref().is_some_and(|request| {
                !self.report.audio.as_ref().is_some_and(|a| request.valid_for(a, self.queued.require_muted))
            });
            let changed = report.audio_error
                || inconsistent_audio
                || expected.zip(self.report.audio.as_ref()).is_some_and(|(v, a)| v != a.volume)
                || expected_muted.zip(self.report.audio.as_ref()).is_some_and(|(m, a)| m != a.muted);
            let mut discarded = false;
            if changed && let Some(Request::Levels { volume, .. }) = &mut self.queued.audio {
                // Keep an explicit mute on the same route, not its stale level.
                discarded = volume.take().is_some();
            }
            if revoked || (discarded && matches!(self.queued.audio, Some(Request::Levels { mute: false, .. }))) {
                if let Some((lease, _)) = self.queued.audio_hotplug_lease.take() {
                    lease.store(false, Ordering::Release);
                }
                self.queued.audio = None;
                self.queued.require_muted = false;
                self.queued.audio_queued_at = None;
            }
            self.report.audio_error = report.audio_error || inconsistent_audio || revoked || discarded;
            self.audio_at = Some(now);
            // Bounded single fast recovery read if audio or its output list vanished mid-hotplug.
            // A first desktop wake can legitimately miss its short deadline. A Wire
            // levels read deliberately omits topology. Recover on the slow worker
            // without retry-looping the fast thread or waiting for another open.
            if job.read_levels && self.report.audio.as_ref().is_none_or(|a| a.outputs.is_empty()) {
                self.queued.read_audio = true;
            }
            let dropped_audio = self.report.audio.is_none() && had_audio;
            let dropped_outputs = had_outputs && self.report.audio.as_ref().is_some_and(|a| a.outputs.is_empty());
            self.audio_retry = if dropped_audio || dropped_outputs {
                Some(now + Duration::from_millis(350))
            } else {
                None
            };
            // Level-only observations may omit the graph. Missing physical audio
            // still revokes queued and in-flight hotplug authority. A full graph
            // sampled before the last Mono cutover cannot re-arm it.
            let missing_graph = self.report.audio.as_ref()
                .is_none_or(|a| !job.read_levels && a.outputs.is_empty());
            let observed = report.audio_route_sampled_at.unwrap_or(now);
            if missing_graph || !audio_mixer::mono::mixer_read_current(observed) {
                self.retire_unverified_hotplug_route();
            } else if !job.read_levels && let Some(audio) = self.report.audio.clone() {
                let prefs = self.live_audio_prefs();
                let dev = output_to_mixer_device(&audio.current, audio.volume, audio.muted);
                // Only auto-mute speakers on passive hotplug refreshes when user enabled auto_mute_on_unplug.
                let allow_auto_mute =
                    job.read_audio && job.audio.is_none() && prefs.auto_mute_on_unplug;
                let mute = self.unplug_guard.observe_active_output(dev.as_ref(), allow_auto_mute).is_some();
                if self.queued.audio.is_none() {
                    let ceiling = prefs.max_safe_volume_pct;
                    if self.unplug_guard.speaker_needs_cap
                        && u16::from(audio_mixer::hotplug_volume(audio.volume, ceiling)) < audio.volume {
                        self.queued.audio = Some(Request::LimitSpeaker {
                            target: audio.current.target, ceiling, mute,
                        });
                        self.queued.audio_hotplug_lease = Some((Arc::new(std::sync::atomic::AtomicBool::new(true)), observed));
                        self.queued.audio_queued_at = Some(now);
                    } else if mute {
                        self.queued.levels(&audio.current.target, None, true);
                        self.queued.audio_hotplug_lease = Some((Arc::new(std::sync::atomic::AtomicBool::new(true)), observed));
                        self.queued.audio_queued_at = Some(now);
                    }
                }
            }
        }
        if job.changes_card_route() { self.retire_track_route(Instant::now()); }
        if job.read_mixer || job.mixer.is_some() {
            self.complete_mixer(&job, report.qam_mixer_receipt, report.mixer, report.mixer_sampled_at, report.mixer_error);
        }
        if (job.read_sysfs || job.read_levels || job.light.is_some()) && !stale_light {
            let had_light = self.report.light.is_some();
            // Compare physical levels: a successful 50% request can read
            // back as 57% on a seven-step panel.
            let expected = job.light.as_ref().map(|(key, pct)| key.raw_target(*pct))
                .or_else(|| self.report.light.as_ref().map(|l| l.raw));
            let raw_light_present = report.light.is_some();
            // A changed physical raw that is not this ticket's exact target
            // is external evidence, even on an adaptive job's own completion.
            // An unsuccessful write with unchanged raw remains unconfirmed.
            if self.report.light.as_ref().zip(report.light.as_ref())
                .is_some_and(|(before, after)| before.raw != after.raw
                    && job.adaptive_light.as_ref().is_none_or(|t| after.raw != t.desired)) {
                self.revoke_adaptive();
            }
            let adaptive_confirmed=!report.light_error;
            self.publish_light(report.light.filter(|l| l.id.max > 0 && l.raw <= l.id.max));
            if let Some(ticket)=job.adaptive_light.as_ref(){self.adaptive.complete(ticket,adaptive_confirmed);}

            let invalid_light = raw_light_present && self.report.light.is_none();
            // A panel may return at the same path before the next preflight.
            // Once absence or loss of access is observed, retire its old step.
            let revoked = self.queued.light.as_ref().is_some_and(|(key, _)| {
                report.light_error
                    || invalid_light
                    || !self.report.light.as_ref().is_some_and(|l| l.id == *key && l.writable
                        && expected == Some(l.raw) && self.queued.light_seen_raw.is_none_or(|seen| seen == l.raw))
            });
            if revoked {
                self.queued.light = None;
                self.queued.light_seen_raw = None;
                self.queued.light_queued_at = None;
                self.queued.adaptive_light=None;
            }
            if job.light.is_some() || report.light_error || invalid_light || revoked {
                self.report.light_error = report.light_error || invalid_light || revoked;
            }
            self.light_retry = if self.report.light.is_none() && had_light {
                Some(Instant::now() + Duration::from_millis(350))
            } else {
                None
            };
        }
        if job.read_radios || job.radio.is_some() {
            let mut err = report.radio_error;
            if let Some(req) = self.queued.radio {
                let cancel = if err != RadioError::None {
                    Some(err)
                } else {
                    let (_, r) = self.network_readback(Instant::now());
                    if req.disables_wifi() && r.ssh_active {
                        Some(RadioError::SshSessionActive)
                    } else {
                        match req.current_state(&r) {
                            RadioState::Unavailable => Some(RadioError::Unavailable),
                            RadioState::Unknown => Some(RadioError::Unconfirmed),
                            RadioState::On | RadioState::Off => None,
                        }
                    }
                };
                if let Some(reason) = cancel {
                    self.queued.radio = None;
                    self.queued.radio_queued_at = None;
                    if let Some(id) = self.queued.qam_radio_id.take() {
                        self.finish_qam_radio(id, Err(reason), Instant::now());
                    }
                    err = reason;
                }
            }
            self.report.radio_error = err;
            if job.radio.is_some_and(RadioRequest::affects_bluetooth) && err == RadioError::None {
                self.bt_quick_issue = None;
            }
        }
        if job.read_clock {
            self.report.clock = report.clock;
            self.report.clock_read_at = report.clock_read_at;
            self.report.clock_wake = report.clock_wake;
            self.report.clock_window = report.clock_window;
        }
        let (light, audio) = self.level_fields();
        if (light, audio) != prior_levels {
            tracing::debug!(target: "aurora-controls",
                light_raw = ?light.map(|v| v.0), light_max = ?light.map(|v| v.1),
                light_pct = ?light.map(|v| v.2), audio_vol = ?audio.map(|v| v.0),
                audio_muted = ?audio.map(|v| v.1), "host levels changed");
        }
    }

    fn replace_qam_audio_invocation(
        &mut self, scope: Option<(AudioScope, Arc<std::sync::atomic::AtomicBool>)>,
    ) {
        if let Some((_, lease)) = self.qam_audio_owner.take() {
            lease.store(false, Ordering::Release);
        }
        self.qam_invocation_generation = self.qam_invocation_generation.wrapping_add(1);
        self.qam_mixer_receipt = None;
        self.qam_track_receipt_sample = None;
        self.qam_output_receipt = None;
        self.report.qam_pulse = None;
        self.qam_pulse_attempt_at = None;
        self.qam_mixer_probe_targets = None;
        self.qam_mixer_probe_dispatched.clear();
        self.qam_audio_owner = scope;
    }

    fn observe_track_output_inventory(&mut self, actual: Option<&Audio>) -> bool {
        let current_changed = match (self.report.audio.as_ref(), actual) {
            (Some(a), Some(b)) => a.current.target != b.current.target,
            (None, None) => false,
            _ => true,
        };
        let Some(actual) = actual else {
            self.mixer_track_inventory = None;
            return current_changed;
        };
        // A levels-only Wire read may omit the inventory while still proving
        // the current target. Do not confuse that with removal of all sinks.
        if actual.outputs.is_empty() { return current_changed; }
        let old = self.mixer_track_inventory.as_ref().or_else(||
            self.report.audio.as_ref().filter(|audio| !audio.outputs.is_empty()));
        let changed = old.is_some_and(|old| !same_track_output_inventory(Some(old), Some(actual)));
        self.mixer_track_inventory = Some(actual.clone());
        current_changed || changed
    }

    fn retire_track_route(&mut self, at: Instant) {
        self.mixer_track_floor = Some(self.mixer_track_floor.map_or(at, |old| old.max(at)));
        self.mixer_track_revision = self.mixer_track_revision.wrapping_add(1);
        self.mixer_global_route_revision = self.mixer_track_revision;
        self.mixer_track_loss_revisions.clear();
        self.qam_mixer_probe_targets = None;
        self.qam_mixer_probe_dispatched.clear();
        for pending in [&self.queued, &self.active, &self.active_fast] {
            if let Some(lease) = &pending.track_route_lease {
                lease.store(false, Ordering::Release);
            }
        }
        if let Some(receipt) = &mut self.qam_mixer_receipt
            && matches!(receipt.endpoint, QamMixerEndpoint::Track { .. }) {
            receipt.outcome = QamMixerOutcome::RejectedStale;
        }
    }

    fn record_lost_tracks(&mut self, lost_ids: impl IntoIterator<Item = u32>, unparseable: bool) {
        let mut any = unparseable;
        let next_rev = self.mixer_track_revision.wrapping_add(1);
        let mut overflow = false;
        for id in lost_ids {
            any = true;
            if !self.mixer_track_loss_revisions.contains_key(&id)
                && self.mixer_track_loss_revisions.len() >= 256
            {
                overflow = true;
            } else {
                self.mixer_track_loss_revisions.insert(id, next_rev);
            }
        }
        if !any {
            return;
        }
        self.mixer_track_revision = next_rev;
        if unparseable || overflow {
            self.mixer_global_route_revision = self.mixer_track_revision;
            self.mixer_track_loss_revisions.clear();
        }
    }

    fn observe_mono_track_cutover(&mut self, settled: Option<Instant>) {
        if let Some(at) = settled
            && self.mixer_mono_cutover.is_none_or(|old| at > old)
        {
            self.mixer_mono_cutover = Some(at);
            self.retire_track_route(at);
        }
    }

    fn track_sample_current(&self, at: Instant) -> bool {
        self.mixer_track_floor.is_none_or(|floor| at > floor)
            && !self.switching()
            && ![&self.queued, &self.active, &self.active_fast].into_iter()
                .any(Job::changes_card_route)
            && audio_mixer::mono::mixer_read_current(at)
    }

    fn complete_mixer(
        &mut self,
        job: &Job,
        receipt: Option<QamMixerReceipt>,
        mixer: Option<MixerSnapshot>,
        sampled_at: Option<Instant>,
        legacy_error: Option<bool>,
    ) {
        if job.mixer_visit.as_ref().is_some_and(|(_, visit)| !visit.load(Ordering::Acquire)) {
            return;
        }
        if let Some(ticket) = &job.qam_mixer_ticket {
            let original = &ticket.receipt;
            if original.invocation_generation != self.qam_invocation_generation
                || self.qam_mixer_receipt.as_ref().is_none_or(|current| {
                    current.request_id != original.request_id || current.endpoint != original.endpoint
                        || (matches!(original.endpoint, QamMixerEndpoint::Track { .. }) && !current.is_pending())
                })
            {
                return;
            }
            let now = Instant::now();
            let mut receipt = receipt.filter(|reply| {
                reply.request_id == original.request_id
                    && reply.invocation_generation == original.invocation_generation
                    && reply.endpoint == original.endpoint
            }).unwrap_or_else(|| ticket.report_from_worker(now, false, None, None));
            let track_invalid = !job.track_route_live(ticket)
                || (matches!(original.endpoint, QamMixerEndpoint::Track { .. })
                    && !self.track_sample_current(ticket.sample));
            let invalid = if !ticket.lease.load(Ordering::Acquire) || track_invalid {
                receipt.outcome = QamMixerOutcome::RejectedStale;
                true
            } else if now >= ticket.deadline() {
                receipt.outcome = QamMixerOutcome::TimedOut;
                true
            } else {
                false
            };
            // A delayed track completion must not replace or clear a newer
            // independently published graph, nor claim its earlier readback.
            let newer_track_sample = matches!(original.endpoint, QamMixerEndpoint::Track { .. })
                && self.mixer_at.is_some_and(|latest| latest > ticket.admitted
                    && sampled_at.is_none_or(|at| at < latest));
            if newer_track_sample {
                receipt.outcome = QamMixerOutcome::RejectedStale;
                self.qam_mixer_receipt = Some(receipt);
                return;
            }
            let same_request_read = mixer.is_some()
                && sampled_at.is_some_and(|at| at >= ticket.admitted && at < ticket.deadline());
            if !same_request_read && matches!(receipt.outcome, QamMixerOutcome::Confirmed(_)) {
                receipt.outcome = QamMixerOutcome::Unconfirmed;
            }
            self.qam_mixer_receipt = Some(receipt);
            if track_invalid {
                // An old track completion cannot clear or publish unrelated mic/master data.
                return;
            }
            if invalid || !same_request_read {
                // Unknown after a missing proof. A later, independent
                // observation can reestablish the route, but never this receipt.
                self.mixer_publish_floor = Some(now);
                if let QamMixerEndpoint::Track { id, .. } = &original.endpoint {
                    // Record per-track losses so an unpainted gap cannot inherit
                    // an old gesture, while keeping mixer_global_route_revision
                    // separate for real Mono/Sink hardware cutovers.
                    let mut ids = Vec::new();
                    let mut unparseable = false;
                    if let Ok(num) = id.parse::<u32>() {
                        ids.push(num);
                    } else {
                        unparseable = true;
                    }
                    if let Some(prior) = self.report.mixer.as_ref()
                        && prior.stream_backend == Some(StreamBackend::ObservedPulseSinkInput)
                    {
                        let lost = audio_mixer::route_change::lost_proven_tracks(&prior.streams, &[]);
                        ids.extend(lost.lost_ids);
                        unparseable |= lost.unparseable;
                    }
                    self.record_lost_tracks(ids, unparseable);
                }
                self.report.mixer = None;
                self.mixer_at = None;
                return;
            }
        } else if let Some(error) = legacy_error {
            self.report.mixer_error = Some(error);
        }
        if let (Some(mixer), Some(at)) = (mixer, sampled_at)
            && self.mixer_publish_floor.is_none_or(|floor| at >= floor)
            && self.mixer_at.is_none_or(|prev| at >= prev)
        {
            // A Mono switch (or a brief loss of its proof) can settle back
            // to byte-identical rows before the QAM paints again.
            self.observe_mono_track_cutover(audio_mixer::mono::mixer_settled_cutover(at));
            let lost = self.report.mixer.as_ref()
                .filter(|prior| prior.stream_backend == Some(StreamBackend::ObservedPulseSinkInput))
                .map(|prior| {
                    let current_streams: &[AppAudioStream] =
                        if mixer.stream_backend == Some(StreamBackend::ObservedPulseSinkInput) {
                            &mixer.streams
                        } else {
                            &[]
                        };
                    audio_mixer::route_change::lost_proven_tracks(&prior.streams, current_streams)
                });
            // An observed gap (including loss of an editable level on the
            // same proved node) retires this ticket even if its endpoint is
            // still identifiable. A later complete sample is a new read.
            if let Some(receipt) = self.qam_mixer_receipt.as_mut()
                && let QamMixerEndpoint::Track { id, .. } = &receipt.endpoint
                && (receipt.is_pending() || matches!(receipt.outcome, QamMixerOutcome::Confirmed(_)))
                && (receipt.endpoint.observe(&mixer).is_none()
                    || lost.as_ref().is_some_and(|loss| {
                        loss.unparseable
                            || id.parse().is_ok_and(|id| loss.lost_ids.contains(&id))
                    }))
            {
                for pending in [&self.queued, &self.active, &self.active_fast] {
                    if pending.qam_mixer_ticket.as_ref().is_some_and(|ticket| {
                        ticket.receipt.request_id == receipt.request_id
                            && ticket.receipt.invocation_generation == receipt.invocation_generation
                    }) && let Some(lease) = &pending.track_route_lease
                    {
                        lease.store(false, Ordering::Release);
                    }
                }
                receipt.outcome = QamMixerOutcome::RejectedStale;
            }
            if let Some(lost) = lost
                && lost.any()
            {
                // Record only the lost stream IDs. Other rows keep their
                // route and their current readback.
                self.record_lost_tracks(lost.lost_ids, lost.unparseable);
            }
            self.report.mixer = Some(mixer);
            self.mixer_at = Some(at);
        }
    }

    fn mixer_busy(&self) -> bool {
        self.active.mixer.is_some() || self.active_fast.mixer.is_some() || self.queued.mixer.is_some()
    }

    fn queue_settings_mixer(
        &mut self, now: Instant, input: Option<(Instant, &audio_mixer::SettingsAudioNode)>,
    ) -> Duration {
        // The Settings graph and the mixer run independently. A new default
        // can arrive just after the worker sampled the old one. Only request
        // a read: never copy a graph target, gain or mute into the mixer.
        let expiry = self.mixer_at.and_then(|at| (at + MIXER_SAMPLE_VALID).checked_duration_since(now))
            .filter(|left| !left.is_zero()).unwrap_or(SETTINGS_MIXER_RECHECK);
        let wake = SETTINGS_MIXER_RECHECK.min(expiry);
        if self.active.read_mixer || self.active_fast.read_mixer || self.queued.read_mixer || self.mixer_busy() {
            return wake;
        }
        let left = self.mixer_at.and_then(|at| (at + SETTINGS_MIXER_RECHECK).checked_duration_since(now));
        if let Some(left) = left.filter(|left| !left.is_zero()) {
            let recheck = input.is_some_and(|(observed_at, node)| {
                // The next worker observation (including failure) starts
                // after this graph, so one graph cannot cause a retry loop.
                observed_at <= now && self.mixer_at.is_some_and(|at| at < observed_at)
                    && !self.switching() && !self.unavailable
                    && node.is_default && node.target.kind == audio_mixer::SettingsAudioKind::Input
                    && node.target.serial > 0 && !node.target.name.trim().is_empty()
                    && !node.target.name.ends_with(".monitor")
                    && match self.report.mixer.as_ref().and_then(MixerSnapshot::verified_mic_target) {
                        Some(Target::Wire { serial, name, .. }) => !node.matches_wire_source(*serial, name),
                        _ => true,
                    }
            });
            if !recheck { return left.min(wake); }
        }
        self.queued.read_mixer = true;
        wake
    }

    fn settings_audio_pending(&self) -> (bool, bool) {
        (self.queued.read_settings_output || self.active.read_settings_output,
            self.queued.read_mixer || self.active.read_mixer || self.active_fast.read_mixer)
    }

    fn queue_settings_audio(&mut self, now: Instant, allow_output: bool, mismatch: bool,
        input: Option<(Instant, &audio_mixer::SettingsAudioNode)>, published: &Controls)
        -> (SettingsAudioReads, Duration)
    {
        let before = self.settings_audio_pending();
        let cadence = if mismatch { Duration::from_secs(2) } else { Duration::from_secs(4) };
        if allow_output && !before.0
            && self.active.audio.is_none() && self.active_fast.audio.is_none()
            && self.queued.audio.is_none()
            && self.settings_output_attempt_at.is_none_or(|at|
                now.checked_duration_since(at).is_some_and(|age| age >= cadence))
        {
            self.settings_output_attempt_at = Some(now);
            self.queued.read_settings_output = true;
            self.queued.read_audio = true;
        }
        // Same lock and update as the output. Preserve the existing mixer
        // observation/cadence and independent QAM visit binding exactly.
        let wake = self.queue_settings_mixer(now, input);
        if self.queued.read_mixer {
            self.queued.read_settings_mixer = true;
        }
        let (output_pending, mixer_pending) = self.settings_audio_pending();
        // Never retag an older published UI projection with the newer
        // generation from this lock. Compare the actual output witness,
        // raw level and mute, and independently current physical mic sample.
        // These are extra readback fences, not new action authority.
        let output_projection_current = self.settings_output_generation == published.settings_output_generation
            && self.report.settings_output.as_ref() == published.settings_output.as_ref()
            && self.settings_output_lease == published.settings_output_lease
            && self.report.audio.as_ref().is_some_and(|audio|
                published.current.as_ref() == Some(&audio.current)
                && published.raw_volume == Some(audio.volume)
                && published.qam_observed_output_muted == Some(audio.muted));
        let mixer_projection_current = self.fresh_mixer_sample(now).is_some_and(|(m, _)|
            m.verified_mic_target().is_some()
                && published.mic_endpoint == m.mic_target
                && published.mic_source_id == m.mic_source_id
                && published.mic_volume_pct == m.mic_volume_pct
                && published.mic_muted == m.mic_muted);
        (SettingsAudioReads {
            output_generation: self.settings_output_generation,
            output_pending, mixer_pending,
            waiting_before: before.0 || before.1,
            output_projection_current, mixer_projection_current,
        }, cadence.min(wake))
    }

    fn fresh_mixer_sample(&self, now: Instant) -> Option<(&MixerSnapshot, Instant)> {
        let at = self.mixer_at?;
        if self.switching() { return None; }
        self.observed_mixer_sample(at, now)
    }

    #[cfg(test)]
    fn drawn_track_sample(&self, revision: u64, now: Instant) -> Option<(&MixerSnapshot, Instant)> {
        if revision != self.mixer_track_revision { return None; }
        self.fresh_mixer_sample(now)
            .filter(|(_, at)| self.track_sample_current(*at))
    }

    fn track_continuous_since(&self, drawn_revision: u64, track_id: u32) -> bool {
        drawn_revision <= self.mixer_track_revision
            && self.mixer_global_route_revision <= drawn_revision
            && self.mixer_track_loss_revisions.get(&track_id).is_none_or(|&rev| rev <= drawn_revision)
    }

    fn drawn_track_sample_for(
        &self,
        drawn_revision: u64,
        track_id: u32,
        now: Instant,
    ) -> Option<(&MixerSnapshot, Instant)> {
        if !self.track_continuous_since(drawn_revision, track_id) {
            return None;
        }
        self.fresh_mixer_sample(now)
            .filter(|(_, at)| self.track_sample_current(*at))
    }

    fn observed_mixer_sample(&self, at: Instant, now: Instant) -> Option<(&MixerSnapshot, Instant)> {
        if self.unavailable || now.saturating_duration_since(at) >= MIXER_SAMPLE_VALID
        {
            return None;
        }
        Some((self.report.mixer.as_ref()?, at))
    }

    fn admit_qam_mixer(
        &mut self,
        mut request: MixerRequest,
        endpoint: QamMixerEndpoint,
        change: TrackChange,
        before: ObservedMixerLevels,
        sample: Instant,
        now: Instant,
    ) -> QamMixerSubmit {
        if self.mixer_busy() {
            return QamMixerSubmit::Busy;
        }
        let (Some((_, lease)), Some(request_id)) = (
            self.qam_audio_owner.as_ref(),
            self.qam_next_request.checked_add(1),
        ) else {
            return QamMixerSubmit::RejectedStale;
        };
        if !lease.load(Ordering::Acquire) {
            return QamMixerSubmit::RejectedStale;
        }
        let is_track = matches!(endpoint, QamMixerEndpoint::Track { .. });
        if is_track && !self.track_sample_current(sample) {
            return QamMixerSubmit::RejectedStale;
        }
        match (&mut request, is_track) {
            (MixerRequest::QamStreamVolume { intent, .. }, true) =>
                intent.bind_write_evidence(request_id, self.qam_invocation_generation),
            (MixerRequest::QamStreamVolume { .. }, false) | (_, true) => {
                return QamMixerSubmit::RejectedStale;
            }
            (_, false) => {}
        }
        let receipt = QamMixerReceipt {
            request_id,
            invocation_generation: self.qam_invocation_generation,
            endpoint,
            outcome: QamMixerOutcome::Accepted,
        };
        self.qam_next_request = request_id;
        self.mixer_publish_floor = Some(now);
        self.qam_mixer_receipt = Some(receipt.clone());
        self.qam_track_receipt_sample = is_track.then_some(sample);
        self.queued.track_route_lease = is_track.then(|| Arc::new(std::sync::atomic::AtomicBool::new(true)));
        self.queued.mixer = Some(request);
        self.queued.qam_mixer_ticket = Some(QamMixerTicket {
            receipt,
            lease: Arc::clone(lease),
            admitted: now,
            sample,
            before,
            change,
        });
        QamMixerSubmit::Accepted { request_id }
    }

    fn switching(&self) -> bool {
        [&self.queued, &self.active, &self.active_fast].iter().any(|job| {
            job.changes_output_route()
        })
    }

    fn qam_output_busy(&self) -> bool {
        [&self.queued, &self.active, &self.active_fast].iter()
            .any(|job| matches!(job.audio, Some(Request::QamOutput { .. })))
    }

    fn admit_qam_switch(
        &mut self, expect_route: u64, output: &Output, next: &Output, now: Instant,
    ) -> Result<QamOutputKey, QamOutputOutcome> {
        if [&self.queued, &self.active, &self.active_fast].iter().any(|j| j.audio.is_some()) {
            return Err(QamOutputOutcome::Pending);
        }
        // Only the explicit Apply may originate a live port switch. A
        // fallback that has no local peer/daemon/serial proof stays read-only.
        let Some(witness) = self.report.qam_pulse.as_ref()
            .filter(|proof| proof.epoch == host::settings_output_epoch())
            .and_then(|proof| proof.switch(&output.target, &next.target, now)) else {
                return Err(QamOutputOutcome::Stale);
            };
        let action = Request::Switch { from: output.target.clone(), to: next.target.clone() };
        let key = self.admit_qam_output(expect_route, output, next, None, action, now)?;
        if let Some(Request::QamOutput { ticket, .. }) = &mut self.queued.audio {
            ticket.pulse_switch = Some(witness);
        }
        Ok(key)
    }

    fn admit_qam_output(
        &mut self, expect_route: u64, output: &Output, next: &Output,
        before: Option<(u16, bool)>, action: Request, now: Instant,
    ) -> Result<QamOutputKey, QamOutputOutcome> {
        if [&self.queued, &self.active, &self.active_fast].iter().any(|j| j.audio.is_some()) {
            return Err(QamOutputOutcome::Pending);
        }
        let (Some((_, lease)), Some(id), Some(audio)) = (
            self.qam_audio_owner.as_ref(),
            self.qam_next_request.checked_add(1),
            self.report.audio.as_ref(),
        ) else {
            return Err(QamOutputOutcome::Stale);
        };
        if !lease.load(Ordering::Acquire) || self.qam_route_generation != expect_route
            || &audio.current != output || before.is_some_and(|seen| seen != (audio.volume, audio.muted))
            || (output != next && (output.target == next.target || !audio.outputs.contains(next)))
            || !action.valid_for(audio, before.is_some_and(|(_, muted)| muted))
        {
            return Err(QamOutputOutcome::Stale);
        }
        let key = QamOutputKey {
            id, invocation: self.qam_invocation_generation, route: expect_route,
            from: output.clone(), to: next.clone(),
        };
        let invocation = Arc::clone(lease);
        if output != next { self.retire_track_route(now); }
        self.qam_next_request = id;
        self.qam_output_receipt = Some(QamOutputReceipt {
            key: key.clone(), observed_route: self.qam_route_generation, outcome: QamOutputOutcome::Pending,
        });
        self.queued.require_muted = before.is_some_and(|(_, muted)| muted);
        self.queued.audio = Some(Request::QamOutput {
            ticket: QamOutputTicket {
                key: key.clone(), invocation,
                route: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                deadline: now + Duration::from_secs(2), before, pulse_switch: None,
            },
            action: Box::new(action),
        });
        Ok(key)
    }

    fn level_fields(&self) -> (Option<(u32, u32, u8)>, Option<(u16, bool)>) {
        (self.report.light.as_ref().map(|l| (l.raw, l.id.max, l.percent())),
         self.report.audio.as_ref().map(|a| (a.volume, a.muted)))
    }

    /// Compare projections inside the completion lock, not the age/generation of probes.
    /// An active write always publishes so an interaction can settle immediately.
    fn before_passive(&self, job: &Job) -> Option<(SystemStatus, Option<u64>)> {
        if job.read_mono_output.is_some() { return None; } // private receipt not in SystemStatus
        // A requested ALS completion needs one repaint so its consumer can
        // observe the result and schedule the next fresh read or backoff.
        (job.read_ambient.is_none() && job.passive_read() && !self.wake.is_empty()).then(|| {
            let wall = clock::wall_seconds();
            (self.visible_snapshot(wall), wall)
        })
    }

    fn visible_snapshot(&self, wall: Option<u64>) -> SystemStatus {
        let mut status = self.cached();
        status.clock = self.visible_clock(wall, Instant::now())
            .map_or_else(|| "--:--".into(), |(text, _)| text.to_owned());
        status
    }

    fn visible_clock(&self, wall: Option<u64>, now: Instant) -> Option<(&str, u64)> {
        let utc = wall?;
        if self.report.clock_wake? != crate::odin_resume::recovery::global_wake_epoch() {
            return None;
        }
        let (stamp, text) = self.report.clock.as_ref()?;
        let window = self.report.clock_window?;
        clock::age_remaining(now, self.report.clock_read_at?, clock::MAX_AGE)?;
        clock::sample_is_current(utc, *stamp, window).then_some((text.as_str(), window.1))
    }

    fn completion_wakes(&mut self, before: Option<(SystemStatus, Option<u64>)>) -> Vec<egui::Context> {
        let changed = before.is_none_or(|(old, wall)| old != self.visible_snapshot(wall));
        let idle = self.queued.empty() && self.active.empty() && self.active_fast.empty()
            && !self.wifi_live_queued && self.wifi_live_active.is_none()
            && !self.health_live_pending();
        if idle {
            let ctx = std::mem::take(&mut self.wake);
            if changed { ctx } else { Vec::new() }
        } else if changed {
            self.wake.clone()
        } else {
            Vec::new()
        }
    }

    fn has_light_work(&self)->bool{
        self.queued.light.is_some() || self.active.light.is_some() || self.active_fast.light.is_some()
    }
    fn cancel_queued_adaptive(&mut self){
        if self.queued.adaptive_light.take().is_some(){
            self.queued.light=None;
            self.queued.light_seen_raw=None;
            self.queued.light_queued_at=None;
        }
    }
    fn revoke_adaptive(&mut self){
        self.adaptive.stop();
        self.adaptive.probe=None;
        self.cancel_queued_adaptive();
    }
    fn retire_ambient(&mut self){
        self.adaptive.clear_owner();
        self.cancel_queued_adaptive();
        self.ambient.invalidate();
        self.queued.read_ambient=None;
        self.queued.ambient_permit=None;
    }
    fn publish_light(&mut self, latest: Option<Light>) {
        if self.report.light != latest {
            self.light_observation_revision = self.light_observation_revision.wrapping_add(1);
            let route_changed = match (&self.report.light, &latest) {
                (Some(previous), Some(now)) => previous.id != now.id || previous.writable != now.writable,
                _ => true, // equality above already excluded two missing samples
            };
            if route_changed {
                self.light_route_revision = self.light_route_revision.wrapping_add(1);
                self.revoke_adaptive();
            }
        }
        self.report.light = latest;
    }

    fn manual_light_blocked(&self) -> bool {
        self.active.light.is_some() || self.active_fast.light.is_some()
            || (self.queued.light.is_some() && self.queued.adaptive_light.is_none())
    }

    fn light_readback_target(&mut self, seen: super::display_ergonomics::BacklightReadback<&Backlight>,
        percent: u8) -> Option<u8>
    {
        // A read/authorize/queue transaction against the same observed raw
        // sample. Equal rounded percentages are not proof of continuity.
        if self.shutdown || self.unavailable || !self.current() || seen.revision != self.light_observation_revision
            || !self.report.light.as_ref().is_some_and(|l| l.id.max > 0
                && l.matches_write(seen.key, Some(seen.raw)) && l.percent() == seen.percent)
        {
            self.report.light_error = true;
            return None;
        }
        let requested = percent.clamp(5, 100);
        // One coarse hardware step can cover several UI picks.
        (seen.key.raw_target(requested) != seen.raw).then_some(requested)
    }

    fn queue_observed_light(&mut self, key: &Backlight, raw: u32, requested: u8) {
        self.queued.light = Some((key.clone(), requested));
        self.queued.light_seen_raw = Some(raw);
    }

    fn admit_light_readback(&mut self, seen: super::display_ergonomics::BacklightReadback<&Backlight>,
        percent: u8) -> bool
    {
        if self.has_light_work() {
            return false;
        }
        let Some(requested) = self.light_readback_target(seen, percent) else { return false; };
        self.queue_observed_light(seen.key, seen.raw, requested);
        true
    }

    fn admit_manual_light_readback(&mut self, seen: super::display_ergonomics::BacklightReadback<&Backlight>,
        percent: u8) -> bool
    {
        if self.manual_light_blocked() {
            return false;
        }
        let Some(requested) = self.light_readback_target(seen, percent) else { return false; };
        // A delayed gesture, duplicate physical level, or in-flight job
        // must not turn adaptive mode off. Only a validated new manual
        // write can displace an adaptive write that hasn't started yet.
        let replacing = self.queued.adaptive_light.is_some();
        self.revoke_adaptive();
        self.queue_observed_light(seen.key, seen.raw, requested);
        if replacing { self.queued.light_queued_at = Some(Instant::now()); }
        true
    }

    fn invalidate_light_input(&mut self) {
        // A mode gesture changes which intent owns this readback, even
        // when it doesn't change the actual raw value or the panel route.
        self.light_observation_revision = self.light_observation_revision.wrapping_add(1);
    }

    fn observe_nav_output_route(&mut self) {
        let Some(audio) = self.report.audio.as_ref() else {
            return;
        };
        let next = NavPlaybackEndpoint::from_observation(
            audio,
            self.report.settings_output.as_ref(),
            self.report.qam_pulse.as_ref(),
        );
        match &mut self.nav_output_endpoint {
            Some(current) if current.same_current_endpoint(&next) => {
                current.merge_from(next);
            }
            slot => {
                self.nav_output_route_id = self.nav_output_route_id.wrapping_add(1).max(1);
                *slot = Some(next);
            }
        }
    }

    fn cached(&self) -> SystemStatus {
        self.cached_at(Instant::now())
    }

    fn cached_at(&self, now: Instant) -> SystemStatus {
        let mut status = SystemStatus::default();
        let (mut health, radios) = self.network_readback(now);
        // Only the original battery observation can authorize the pack
        // display, never another radio/link read or repaint.
        if self.battery_observation.is_none_or(|stamp| !stamp.fresh(now)) {
            health.battery = Battery::Unknown;
        }
        health.apply_owned(&mut status);
        let state = &mut status.controls;
        state.unavailable = self.unavailable;
        state.loading = self.refresh.last.is_none()
            || (self.audio_at.is_none() && (self.queued.read_audio || self.active.read_audio
                || self.queued.read_levels || self.active.read_levels || self.active_fast.read_levels));
        state.audio_error = self.report.audio_error || self.report.mixer_error.unwrap_or(false);
        state.light_error = self.report.light_error;
        state.light_observation_revision = self.light_observation_revision;
        state.light_route_revision = self.light_route_revision;
        state.switching = self.switching();
        state.qam_route_generation = self.qam_route_generation;
        state.settings_output_generation=self.settings_output_generation;
        state.settings_output_read_pending = !state.unavailable && self.settings_audio_pending().0;
        state.qam_output_receipt = self.qam_output_receipt.clone();
        state.radios = radios;
        state.qam_explicit_airplane = self.report.radios.zip(self.radio_observation)
            .filter(|(sample, stamp)| stamp.fresh(now) && sample.airplane_mode == radios.airplane_mode)
            .and_then(|(sample, stamp)| match sample.airplane_mode {
                RadioState::On => Some((true, stamp)),
                RadioState::Off => Some((false, stamp)),
                _ => None,
            });
        for request in [self.active.radio, self.queued.radio].into_iter().flatten() {
            state.pending_wifi_radio |= request.affects_wifi();
            state.pending_bluetooth_radio |= request.affects_bluetooth();
        }
        state.bt_quick_in_flight = self.bt_quick_worker.is_some();
        state.pending_bluetooth_radio |= state.bt_quick_in_flight;
        state.pending_radio = state.pending_wifi_radio || state.pending_bluetooth_radio;
        state.wifi_busy = self.active.wifi.is_some() || self.queued.wifi.is_some();
        state.wifi_scanning = [&self.active, &self.queued].into_iter()
            .any(|job| matches!(job.wifi.as_ref(), Some(WifiRequest::Scan)));
        state.wifi_hidden_join_pending = [&self.active, &self.queued].into_iter()
            .any(|job| matches!(job.wifi.as_ref(), Some(WifiRequest::Connect { hidden: true, .. })));
        state.wifi_change_pending = [&self.active, &self.queued].into_iter()
            .any(|job| job.wifi.as_ref().is_some_and(WifiRequest::changes_association));
        if state.wifi_read_pending() {
            // Even raw snapshot consumers must not see the previous SSID/strength
            // during a real association or radio change; keep unrelated RF bits.
            status.health.wifi_details.ssid = None;
            status.health.wifi_details.signal = None;
        }
        state.bt_quick_issue = self.bt_quick_issue;
        state.bt_quick_is_primary = self.report.radio_error == RadioError::None;
        state.radio_error = if self.report.radio_error == RadioError::None {
            self.bt_quick_issue.map_or(RadioError::None, BtQuickIssue::radio)
        } else { self.report.radio_error };
        state.qam_radio_receipt = self.qam_radio_receipt.map(|receipt| receipt.current(now));
        if let Some(a) = &self.report.audio {
            state.current = Some(a.current.clone());
            state.outputs = a.outputs.clone();
            if let (Some(proof), Some((_, owner))) = (&self.report.qam_pulse, &self.qam_audio_owner) {
                state.qam_switch_menu = QamSwitchMenu::project(proof, &a.current, &a.outputs,
                    owner, host::settings_output_epoch(), now);
            }
            state.raw_volume = Some(a.volume);
            state.qam_observed_output_muted = Some(a.muted);
            state.decky_audio_observed_at = self.audio_at;
            state.settings_output = self.report.settings_output.clone();
            state.settings_output_lease=self.settings_output_lease.clone();
            state.nav_output_route = (self.nav_output_route_id != 0).then_some(self.nav_output_route_id);
            status.volume_percent = Some(a.volume.min(100) as u8);
            status.volume_muted = a.muted;
            status.can_set_volume = !state.switching && !self.unavailable;
        }
        if !state.loading && let Some((m, at)) = self.fresh_mixer_sample(now) {
            if self.track_sample_current(at) {
                state.app_streams = m.streams.clone();
                state.app_stream_backend = m.stream_backend;
            }
            state.bt_audio_cards = m.bt_audio_cards.clone();
            if m.verified_mic_target().is_some() {
                state.mic_source_id = m.mic_source_id.clone();
                state.mic_endpoint = m.mic_target.clone();
                state.mic_volume_pct = m.mic_volume_pct;
                state.mic_muted = m.mic_muted;
                status.mic_volume_percent = m.mic_volume_pct.map(|v| v.min(100));
                status.mic_muted = m.mic_muted.unwrap_or(false);
                status.can_set_mic = m.mic_volume_pct.is_some();
            }
        }
        if !state.loading && state.switching && let Some((m, _)) = self.mixer_at
            .and_then(|at| self.observed_mixer_sample(at, now))
            && m.verified_mic_target().is_some()
        {
            // Display only. qam_microphone_target() still denies writes
            // throughout the switch, and no app-stream state is republished.
            state.mic_source_id = m.mic_source_id.clone();
            state.mic_endpoint = m.mic_target.clone();
            state.mic_volume_pct = m.mic_volume_pct;
        }
        state.track_route_revision = self.mixer_track_revision;
        state.global_track_route_revision = self.mixer_global_route_revision;
        state.track_loss_revisions = self.mixer_track_loss_revisions.clone();
        state.qam_mixer_receipt = self.qam_mixer_receipt.clone();
        if let Some(receipt) = &mut state.qam_mixer_receipt {
            if matches!(receipt.endpoint, QamMixerEndpoint::Track { .. })
                && self.qam_track_receipt_sample.is_none_or(|at| !self.track_sample_current(at)) {
                receipt.outcome = QamMixerOutcome::RejectedStale;
            } else if let Some(ticket) = self.queued.qam_mixer_ticket.as_ref()
                .or(self.active_fast.qam_mixer_ticket.as_ref())
                .or(self.active.qam_mixer_ticket.as_ref())
                && ticket.receipt.request_id == receipt.request_id
                && receipt.is_pending() && now >= ticket.deadline()
            {
                receipt.outcome = QamMixerOutcome::TimedOut;
                if matches!(&receipt.endpoint, QamMixerEndpoint::Microphone { .. }) {
                    state.mic_source_id = None;
                    state.mic_endpoint = None;
                    state.mic_volume_pct = None;
                    state.mic_muted = None;
                    status.mic_volume_percent = None;
                    status.mic_muted = false;
                    status.can_set_mic = false;
                }
            } else if matches!(receipt.outcome, QamMixerOutcome::Confirmed(_))
                && self.fresh_mixer_sample(now)
                    .and_then(|(m, _)| receipt.endpoint.observe(m)).is_none()
            {
                // Historical proof is not a current source after a route loss.
                receipt.outcome = QamMixerOutcome::RejectedStale;
            }
        }
        if !state.unavailable {
            state.ethernet_sampled_at = self.report.ethernet_readback.as_ref().map(|(_, stamp)| stamp.at);
            state.ethernet_readback = self.report.ethernet_readback.as_ref()
                .filter(|(_, stamp)| now.checked_duration_since(stamp.at)
                    .is_some_and(|age| age < ETHERNET_VALID))
                .and_then(|(readback, _)| readback.clone());
        }
        if !state.unavailable && !state.wifi_read_pending() {
            state.default_route_interfaces = self.report.default_route_interfaces.as_ref()
                .filter(|(_, stamp)| now.checked_duration_since(stamp.at)
                    .is_some_and(|age| age < ETHERNET_VALID)
                    && self.wifi_cutover.is_none_or(|edge| stamp.follows(edge))
                    && self.network_details_wake_floor.is_none_or(|floor| stamp.new_detail_after(floor)))
                .map(|(interfaces, _)| interfaces.clone())
                .unwrap_or_default();
        }
        let wifi_associated =
            !state.unavailable && !state.wifi_read_pending() && status.health.wifi == Wifi::Connected;
        if let Some(w) = &self.report.wifi {
            state.wifi_networks = w.networks.clone();
            state.wifi_scan_epoch = self.wifi_scan_epoch;
            state.wifi_scan_device_ready = w.scan_device.is_some();
            state.saved_wifi = w.saved.clone();
            if wifi_associated {
                state.wifi_detail = w.detail.clone();
            } else {
                for profile in &mut state.saved_wifi { profile.active = false; }
                for access_point in &mut state.wifi_networks { access_point.in_use = false; }
            }
        }
        if wifi_associated {
            state.scoped_wifi_readback = self.report.wifi_route_details.as_ref()
                .filter(|(_, stamp)| {
                    now.checked_duration_since(stamp.at).is_some_and(|age| age < WIFI_DETAIL_VALID)
                        && self.wifi_cutover.is_none_or(|edge| stamp.follows(edge))
                        && self.wifi_route_floor.is_none_or(|floor| stamp.follows(floor))
                        && self.network_details_wake_floor.is_none_or(|floor| stamp.new_detail_after(floor))
                })
                .map(|(group, stamp)| (group.clone(), stamp.at));
            state.wifi_network_details = self.report.wifi.as_ref()
                .and_then(|snap| snap.scoped_details.as_ref())
                .filter(|(_, at)| now.saturating_duration_since(*at) < WIFI_DETAIL_VALID)
                .map(|(details, _)| details.clone());
        }
        state.wifi_status = (!state.wifi_read_pending()).then(|| self.report.wifi_status.clone()).flatten();
        if let Some(mut reply) = self.report.wifi_join_reply.as_ref()
            .filter(|reply| reply.fresh(now)).cloned()
        {
            // Drop the re-entry capability when its exact saved profile,
            // access point or adapter has disappeared from the live inventory.
            reply.saved_retry = reply.saved_retry.take()
                .filter(|ap| self.report.wifi.as_ref().is_some_and(|scan| ap.saved_retry_matches(scan)));
            state.wifi_join_reply = Some(reply);
        }
        state.wifi_receipt_epoch = self.wifi_receipt_epoch;
        state.wifi_disconnect_ticket = self.current_wifi_disconnect(now).map(|lease| lease.id);
        state.connected_details_association = self.connected_details_association(now);
        state.pending_mixer = self.mixer_busy();
        state.qam_mic_read_pending = !state.unavailable
            && (self.queued.read_mixer || self.active.read_mixer || self.active_fast.read_mixer);
        state.qam_mic_absent = !state.loading && !state.pending_mixer
            && self.fresh_mixer_sample(now).is_some_and(|(m, at)| {
                now.checked_duration_since(at).is_some_and(|age| age < MIXER_SAMPLE_VALID)
                    && self.mixer_publish_floor.is_none_or(|floor| at >= floor)
                    && self.qam_mic_absence_floor.is_none_or(|floor| at >= floor)
                    && m.observed_no_mic_source && m.mic_source_id.is_none()
                    && m.mic_target.is_none() && m.mic_volume_pct.is_none() && m.mic_muted.is_none()
            });
        if state.pending_mixer {
            status.can_set_mic = false;
        }
        if let Some(l) = &self.report.light {
            state.light = Some(l.id.clone());
            state.light_raw = Some(l.raw);
            status.brightness_percent = Some(l.percent());
            status.can_set_brightness = l.writable && l.id.max > 0 && !self.unavailable;
        }
        // Overlay only requests for the same device. Coalescing can replace
        // a queued step while the previous write is still being verified.
        for job in [&self.active, &self.active_fast, &self.queued] {
            if let Some(Request::QamOutput { ticket, .. }) = &job.audio {
                state.pending_audio = true;
                status.can_set_volume = false;
                if let Some(receipt) = &mut state.qam_output_receipt
                    && receipt.key == ticket.key && receipt.outcome == QamOutputOutcome::Pending
                    && !ticket.live(now)
                {
                    receipt.outcome = ticket.outcome(now, false, None);
                }
            }
            if matches!(job.audio, Some(Request::Unmute { .. })) {
                state.pending_audio = true;
                status.can_set_volume = false;
            }
            if let Some(Request::Levels { target, volume, mute }) = &job.audio
                && state.current.as_ref().is_some_and(|o| o.target == *target)
            {
                status.volume_percent = volume.or(status.volume_percent);
                status.volume_muted |= *mute;
                state.pending_audio = true;
            }
            if job.light.is_some() {
                // The displayed value is always the latest observed raw light.
                // A pending intent never projects its requested quantized level.
                state.pending_light = true;
                status.can_set_brightness = false;
            }
        }
        status
    }
}

#[test]
fn w52_ambient_job_stays_on_existing_slow_lane_and_rejects_other_ticket() {
    let mut state = State::default();
    let now = Instant::now();
    assert!(!state.has_slow_work(), "no new default read");
    let ticket = state.ambient.request(now).unwrap();
    state.queued.read_ambient = Some(ticket);
    assert!(state.has_slow_work());
    assert!(state.next_fast().empty(), "ALS must never reach the interactive worker");
    let (job, ag, lg) = state.next_slow();
    assert_eq!(job.read_ambient, Some(ticket));
    let sample = ambient_light::Sample {
        source: ambient_light::Source { directory: (1, 2), attribute: (1, 3), calibration: None },
        lux: 0.0,
    };
    state.complete_slow(Report {
        ambient: Some((ticket + 1, now, Ok(sample))),
        ..Report::default()
    }, ag, lg);
    assert_eq!(state.ambient.view(now), AmbientLightView::Unavailable(AmbientIssue::Stale));
    assert!(!state.has_slow_work());
}

type Shared = Arc<(Mutex<State>, Condvar)>;

async fn drive_bt_quick_connect(
    live: &dyn Fn() -> bool, budget: Duration,
    work: impl std::future::Future<Output = Result<(), BtQuickIssue>>,
) -> Result<(), BtQuickIssue> {
    let revoked = async {
        while live() { tokio::time::sleep(Duration::from_millis(25)).await; }
    };
    tokio::select! {
        biased;
        _ = revoked => Err(BtQuickIssue::TargetChanged),
        outcome = tokio::time::timeout(budget, work) =>
            outcome.unwrap_or(Err(BtQuickIssue::TimedOut)),
    }
}

// A native device-row connection narrows the existing quick-connect worker:
// the observed address alone is never enough and no generic target is selected.
struct PaintedBtConnect {
    target: super::bluez_manager::BtDeviceWitness,
    at: Instant,
    current_owner: Box<dyn Fn() -> bool + Send + Sync>,
}
impl PaintedBtConnect {
    fn permits(&self, selected: &super::bluez_manager::BtDeviceWitness, now: Instant) -> bool {
        self.target == *selected && selected.paired && !selected.connected
            && now.checked_duration_since(self.at).is_some_and(|age| age < Duration::from_secs(6))
            && (self.current_owner)()
    }
}

async fn run_bt_quick_connect(
    shared: &Shared, id: u64, adapter: &str, mac: Option<&str>, painted: Option<&PaintedBtConnect>,
) -> Result<(), BtQuickIssue> {
    use super::bluez_manager::native;
    let live = || shared.0.lock().is_ok_and(|state| state.quick_connect_live(id)
        && (painted.is_none() || [&state.active, &state.active_fast, &state.queued].iter()
            .all(|job| job.radio.is_none())))
        && painted.is_none_or(|p| p.permits(&p.target, Instant::now()));
    let work = async {
        if !live() { return Err(BtQuickIssue::TargetChanged); }
        let bus = zbus::Connection::system().await
            .map_err(|e| BtQuickIssue::from(native::native_failure(&e)))?;
        let (controller, devices, witnesses, _) = native::bound_snapshot(&bus, adapter).await?;
        let selected = quick_connect_witness(adapter, mac, controller, &devices, &witnesses)?;
        if painted.is_some_and(|p| !p.permits(&selected, Instant::now())) {
            return Err(BtQuickIssue::TargetChanged);
        }
        if !live() { return Err(BtQuickIssue::TargetChanged); }
        let cmd = build_hci_quick_connect_cmd(adapter, &selected.mac).map_err(|_| BtQuickIssue::TargetChanged)?;
        // This existing native method owns DeviceScopeMonitor, exact prewrite
        // Paired/Connected comparison, single mutation and bound confirmation.
        native::bound_device_action(&bus, adapter, &cmd, &selected, None).await?;
        Ok(())
    };
    drive_bt_quick_connect(&live, Duration::from_secs(3), work).await
}

#[cfg(test)]
fn run<E: host::Executor>(shared: Shared, host: host::Host<E>) {
    run_with(shared, host, execute_host);
}

fn run_with<B: Backend>(shared: Shared, mut host: B, run_job: impl Fn(&mut B, &Job, &dyn Fn() -> bool) -> Report) {
    let (lock, cv) = &*shared;
    loop {
        let job = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !state.shutdown && (state.queued.empty() || !state.current()) {
                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.shutdown {
                return;
            }
            state.next()
        };
        let result = run_job(&mut host, &job, &|| lock.lock().unwrap_or_else(|e| e.into_inner()).running());
        let ctx = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return;
            }
            let before = state.before_passive(&job);
            state.complete(result);
            if state.has_wifi_live_work() { cv.notify_all(); }
            state.completion_wakes(before)
        };
        for c in ctx {
            crate::perf_trace::wake(crate::perf_trace::Wake::Controls);
            c.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

fn run_fast<B: Backend>(shared: Shared, mut host: B, run_job: impl Fn(&mut B, &Job, &dyn Fn() -> bool) -> Report) {
    let (lock, cv) = &*shared;
    loop {
        let job = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !state.shutdown && (!state.has_fast_work() || !state.current()) {
                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.shutdown {
                return;
            }
            state.next_fast()
        };
        let result = run_job(&mut host, &job, &|| lock.lock().unwrap_or_else(|e| e.into_inner()).running_fast());
        let ctx = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return;
            }
            let before = state.before_passive(&job);
            state.complete_fast(result);
            // A bounded levels probe may have requested an ordinary route refresh.
            if state.has_slow_work() { cv.notify_all(); }
            state.completion_wakes(before)
        };
        for c in ctx {
            crate::perf_trace::wake(crate::perf_trace::Wake::Controls);
            c.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

fn run_slow<B: Backend>(shared: Shared, mut host: B, run_job: impl Fn(&mut B, &Job, &dyn Fn() -> bool) -> Report) {
    let (lock, cv) = &*shared;
    loop {
        let (job, audio_gen, light_gen) = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !state.shutdown && (!state.has_slow_work() || !state.current()) {
                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.shutdown {
                return;
            }
            state.next_slow()
        };
        let result = run_job(&mut host, &job, &|| lock.lock().unwrap_or_else(|e| e.into_inner()).running());
        let ctx = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return;
            }
            let before = state.before_passive(&job);
            state.complete_slow(result, audio_gen, light_gen);
            // A passive unplug can enqueue a safety write on the other lane.
            if state.has_fast_work() || state.has_wifi_live_work() { cv.notify_all(); }
            state.completion_wakes(before)
        };
        for c in ctx {
            crate::perf_trace::wake(crate::perf_trace::Wake::Controls);
            c.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

// One dedicated read-only lane, independent of slower sysfs/BT/audio jobs.
// Each attempt owns its original monotonic sample time and bounded budget.
fn run_wifi_live<E: host::Executor>(shared: Shared, mut exec: E) {
    let (lock, cv) = &*shared;
    loop {
        let ticket = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !state.shutdown && (!state.has_wifi_live_work() || !state.current()) {
                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.shutdown { return; }
            state.next_wifi_live(Instant::now())
        };
        let deadline = ticket.at + WIFI_LINK_BUDGET;
        exec.begin(deadline);
        exec.invalidate_radio_cache();
        let (wifi, details) = super::telemetry::read_live_wifi(|tool, args| {
            if Instant::now() >= deadline || !lock.lock().unwrap_or_else(|e| e.into_inner()).wifi_live_current(ticket) {
                return None;
            }
            exec.command(tool, args)
        });
        let ctx = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown { return; }
            state.complete_wifi_live(ticket, wifi, details, Instant::now());
            if state.has_slow_work() || state.has_wifi_live_work() { cv.notify_all(); }
            // Even an unchanged sample has a new deadline. The next root
            // pass must schedule its early refresh and original expiry.
            state.completion_wakes(None)
        };
        for c in ctx {
            crate::perf_trace::wake(crate::perf_trace::Wake::Controls);
            c.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

fn run_health_live<E: host::Executor>(shared: Shared, kind: LiveHealthKind, mut exec: E) {
    let (lock, cv) = &*shared;
    loop {
        let ticket = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !state.shutdown && (!state.has_health_live_work(kind) || !state.current()) {
                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.shutdown { return; }
            state.next_health_live(kind, Instant::now())
        };
        let deadline = ticket.at + LIVE_HEALTH_BUDGET;
        let allowed = || Instant::now() < deadline
            && lock.lock().unwrap_or_else(|e| e.into_inner()).health_live_current(kind, ticket);
        exec.begin(deadline);
        exec.invalidate_radio_cache();
        let sample = match kind {
            LiveHealthKind::Battery => LiveHealthSample::Battery(host::collect_battery(&mut exec, &allowed)),
            LiveHealthKind::Bluetooth => LiveHealthSample::Bluetooth(super::telemetry::read_live_bluetooth(
                |tool, args| allowed().then(|| exec.command(tool, args)).flatten())),
        };
        let ctx = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown { return; }
            state.complete_health_live(kind, ticket, sample, Instant::now());
            // Repaint even if unchanged: early-refresh deadline follows this
            // actual observation, not the previous draw.
            state.completion_wakes(None)
        };
        for c in ctx {
            crate::perf_trace::wake(crate::perf_trace::Wake::Controls);
            c.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapshotDemand { Visible, PaintedSaver }

/// A saver sample is either the original full demand, or independent
/// power/health polling with only the original-aged cached Wi-Fi projection.
/// Neither variant guarantees a fresh battery; cached_at still projects
/// expired/unknown readings as unknown and never renews a link stamp.
pub(in crate::bigpicture) enum SaverSnapshot {
    Full(SystemStatus),
    PowerAndCachedLink(SystemStatus),
}

impl SaverSnapshot {
    pub(in crate::bigpicture) fn into_status(self) -> SystemStatus {
        match self {
            Self::Full(status) | Self::PowerAndCachedLink(status) => status,
        }
    }
}

pub struct SystemMonitor {
    shared: Shared,
    started: bool,
    hwinfo_unavailable: bool,
    shown_muted: bool,
    shown_volume: Option<u8>,
    shown_brightness: Option<u8>,
}

impl Default for SystemMonitor {
    fn default() -> Self {
        Self {
            shared: Shared::default(),
            started: false,
            hwinfo_unavailable: false,
            shown_muted: false,
            shown_volume: None,
            shown_brightness: None,
        }
    }
}

impl Drop for SystemMonitor {
    fn drop(&mut self) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.shutdown = true;
        state.queued = Job::default();
        state.active_fast = Job::default();
        state.retire_ambient();
        state.wifi_live_queued = false;
        state.wifi_live_active = None;
        state.battery_live.revoke(false);
        state.bluetooth_live.revoke(false);
        if self.started && !state.unavailable { super::telemetry::invalidate_battery_readback(); }
        state.wake.clear();
        self.shared.1.notify_all();
    }
}

impl SystemMonitor {
    /// Bind once at launcher construction, before the first snapshot.
    pub(crate) fn bind_resume(&self, input: crate::odin_resume::Input) {
        let stamp = input.stamp();
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).resume = Some((input, stamp));
    }

    pub fn is_steam_deck(&self) -> bool {
        super::HARDWARE.get().map_or_else(super::initial_deck_mode, |h| h.is_steam_deck)
    }
    pub fn touchscreen_readback(&self) -> super::TouchscreenReadback {
        super::resolve_touchscreen_readback(
            super::HARDWARE.get().map(|h| h.touchscreen),
            RUNTIME_TOUCHSCREEN.load(Ordering::Relaxed),
            self.hwinfo_unavailable,
        )
    }
    pub fn has_touchscreen(&self) -> bool {
        self.touchscreen_readback().is_detected()
    }
    pub fn display_ppi(&self) -> Option<f32> {
        super::HARDWARE.get().and_then(|h| h.display_ppi_readback.ppi())
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn output_density_wake(&self) -> Option<u64> {
        use crate::odin_resume::recovery::global_wake_epoch;
        let wake = global_wake_epoch();
        let state = self.shared.0.try_lock().ok()?;
        (!state.shutdown && state.current() && wake == global_wake_epoch()).then_some(wake)
    }

    /// Called only while the launcher or one of its modals uses Auto.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn request_current_output_density(&self, ctx: &egui::Context) {
        if let Some(wake) = self.output_density_wake() {
            crate::odin_sway::feedback::schedule_output_density_feedback(ctx, wake);
        } else {
            // A busy/retiring system monitor cannot drive a slow frame.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    pub fn current_output_density(&self) -> super::CurrentOutputDensityReadback {
        use super::{CurrentOutputDensityReadback as Readback, OutputDensityUnavailableReason as Reason};
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let Some(wake) = self.output_density_wake() else {
                return Readback::Unavailable(Reason::Pending);
            };
            let value = crate::odin_sway::feedback::live_current_output_density(wake);
            if self.output_density_wake() != Some(wake) {
                return Readback::Unavailable(Reason::Pending);
            }
            value
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Readback::Unavailable(Reason::MissingProvider)
    }
    pub fn mark_touchscreen(&mut self) {
        RUNTIME_TOUCHSCREEN.store(true, Ordering::Relaxed);
    }

    fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        let probe_or_demo = std::env::args_os().any(|a| a == "--demo")
            || ["AURORA_ISOLATED_PROBE", "AURORA_WAYLAND_PROBE", "AURORA_MENU_PROBE"]
                .iter()
                .any(|k| std::env::var_os(k).is_some());
        if probe_or_demo {
            self.hwinfo_unavailable = true;
            self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).unavailable = true;
            return;
        }
        // Defer DMI/input/EDID hardware discovery onto a one-shot async thread so
        // it never delays the first battery/audio/backlight snapshot (P-P1-1).
        if super::HARDWARE.get().is_none() {
            let wake_shared = Arc::clone(&self.shared);
            if std::thread::Builder::new()
                .name("bp-sys-hwinfo".into())
                .spawn(move || {
                    let _ = host_hardware_info();
                    let wake = wake_shared
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .wake
                        .clone();
                    for c in wake {
                        c.request_repaint_of(egui::ViewportId::ROOT);
                    }
                })
                .is_err()
            {
                self.hwinfo_unavailable = true;
            }
        }
        let shared = Arc::clone(&self.shared);
        let failed = std::thread::Builder::new()
            .name("bp-sys-ctrl".into())
            .spawn(move || {
                if let Some(host) = host::Live::new() {
                    let host = host::Host { exec: OnboardRadioExec::new(host.exec) };
                    if let Some(wifi_host) = host::Live::new() {
                        let wifi_shared = Arc::clone(&shared);
                        let started = std::thread::Builder::new().name("bp-sys-wifi".into())
                            .spawn(move || run_wifi_live(wifi_shared, wifi_host.exec)).is_ok();
                        if started {
                            let mut state = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                            state.wifi_live_enabled = true;
                            state.queue_wifi_live(Instant::now());
                            shared.1.notify_all();
                        }
                    }
                    // Enable split health only after all three independent
                    // readers exist. If startup fails, leave legacy combined
                    // collection working; no second periodic battery owner.
                    let wifi_started = shared.0.lock().unwrap_or_else(|e| e.into_inner()).wifi_live_enabled;
                    if wifi_started {
                        let spawn = |kind, name: &str| host::Live::new().is_some_and(|live| {
                            let shared = Arc::clone(&shared);
                            std::thread::Builder::new().name(name.into())
                                .spawn(move || run_health_live(shared, kind, live.exec)).is_ok()
                        });
                        let battery_started = spawn(LiveHealthKind::Battery, "bp-sys-battery");
                        let bt_started = spawn(LiveHealthKind::Bluetooth, "bp-sys-bluez");
                        if battery_started && bt_started {
                            let mut state = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                            state.health_live_enabled = true;
                            state.queue_health_live(Instant::now());
                            shared.1.notify_all();
                        }
                    }
                    let fast_started = host::Live::new().is_some_and(|fast_host| {
                        let fast_host = host::Host { exec: OnboardRadioExec::new(fast_host.exec) };
                        let fast_shared = Arc::clone(&shared);
                        std::thread::Builder::new()
                            .name("bp-sys-fast".into())
                            .spawn(move || run_fast(fast_shared, fast_host, execute_onboard))
                            .is_ok()
                    });
                    if fast_started {
                        run_slow(shared, host, execute_onboard);
                    } else {
                        run_with(shared, host, execute_onboard);
                    }
                } else {
                    let ctx = {
                        let mut s = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                        s.unavailable = true;
                        s.queued = Job::default();
                        std::mem::take(&mut s.wake)
                    };
                    for c in ctx {
                        c.request_repaint_of(egui::ViewportId::ROOT);
                    }
                }
            })
            .is_err();
        if failed {
            self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).unavailable = true;
        }
    }

    fn update(&mut self, ctx: Option<&egui::Context>, f: impl FnOnce(&mut State)) {
        self.start();
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if s.unavailable || s.shutdown || !s.current() {
            return;
        }
        let was_idle = s.queued.empty();
        let had_fast = s.has_fast_work();
        let had_slow = s.has_slow_work();
        let had_wifi = s.has_wifi_live_work();
        let had_battery = s.has_health_live_work(LiveHealthKind::Battery);
        let had_bt = s.has_health_live_work(LiveHealthKind::Bluetooth);
        let first_audio = s.queued.audio.is_none();
        let first_light = s.queued.light.is_none();
        let first_radio = s.queued.radio.is_none();
        let first_mixer = s.queued.mixer.is_none();
        let first_wifi = s.queued.wifi.is_none();
        f(&mut s);
        if s.wifi_mutating() {
            s.wifi_live_queued = false;
            s.wifi_live_active = None;
            s.wifi_attempt_at = None;
        }
        if s.health_live_enabled && s.bluetooth_mutating() {
            // Retire prior device identity as soon as the real BT write is
            // queued; its late independent result cannot reappear on failure.
            s.bluetooth_live.revoke(false);
            s.bluetooth_observation = None;
            s.report.health.clear_bluetooth(BluetoothPower::Unknown);
        }
        // Never inherit the age of a queued read or renew a merged write.
        if first_audio && s.queued.audio.is_some() {
            s.queued.audio_queued_at = Some(Instant::now());
        }
        if first_light && s.queued.light.is_some() {
            s.queued.light_queued_at = Some(Instant::now());
        }
        if first_radio && s.queued.radio.is_some() {
            s.queued.radio_queued_at = Some(Instant::now());
        }
        if first_mixer && s.queued.mixer.is_some() {
            s.queued.mixer_queued_at = Some(Instant::now());
        }
        if first_wifi && s.queued.wifi.is_some() {
            s.queued.wifi_queued_at = Some(Instant::now());
        }
        if !s.queued.empty() || !s.active.empty() || !s.active_fast.empty()
            || s.wifi_live_queued || s.wifi_live_active.is_some() || s.health_live_pending() {
            if let Some(ctx) = ctx
                && !s.wake.contains(ctx)
            {
                s.wake.push(ctx.clone());
            }
            if was_idle && !s.queued.empty() {
                s.queued.queued_at = Some(Instant::now());
            }
            if (!had_fast && s.has_fast_work()) || (!had_slow && s.has_slow_work())
                || (!had_wifi && s.has_wifi_live_work())
                || (!had_battery && s.has_health_live_work(LiveHealthKind::Battery))
                || (!had_bt && s.has_health_live_work(LiveHealthKind::Bluetooth)) {
                self.shared.1.notify_all();
            }
        }
    }

    /// Every visit requests fresh levels, even when a warm layer has a recent cache.
    /// update registers this viewport and wakes the fast worker without waiting for I/O.
    pub(crate) fn prime_drawer_levels(&mut self, ctx: &egui::Context) {
        self.update(Some(ctx), |s| s.queued.read_levels = true);
    }

    /// Display Settings may call this while its ALS row is visible. It only
    /// submits/coalesces a read to the existing slow worker and returns a local
    /// snapshot. Re-query rather than keeping an observation across frames.
    /// No ALS discovery or timer is enabled for existing callers by default.
    pub(crate) fn request_ambient_light(&mut self, ctx: &egui::Context) -> AmbientLightView {
        let shared=Arc::downgrade(&self.shared);
        self.update(Some(ctx), |s| {
            let now=Instant::now();
            let Some(owner)=s.adaptive.owner().filter(|owner|s.adaptive.owner_live(*owner,now)) else{return;};
            if let Some(ticket) = s.ambient.request(now) {
                s.queued.read_ambient = Some(ticket);
                s.queued.ambient_permit=Some(adaptive::ReadPermit{owner,ticket,shared});
            }
        });
        let (view, retry) = {
            let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown || !state.current() {
                return AmbientLightView::Unavailable(AmbientIssue::Stale);
            }
            if state.unavailable {
                return AmbientLightView::Unavailable(AmbientIssue::ReadFailed);
            }
            let now = Instant::now();
            (state.ambient.view(now), state.ambient.wakeup(now))
        };
        if let Some(delay) = retry {
            ctx.request_repaint_after(delay);
        }
        view
    }

    /// Retire only ambient authority; any already-issued operation finishes
    /// with a real readback and cannot renew its ticket. Ordinary audio and
    /// manual brightness jobs are not canceled.
    pub(crate) fn retire_ambient_session(&self) {
        let mut s=self.shared.0.lock().unwrap_or_else(|e|e.into_inner());
        if s.adaptive.owner().is_some() || s.adaptive.has_session(){s.retire_ambient();}
    }

    pub(in crate::bigpicture) fn ambient_view(&self,owner:adaptive::AmbientOwner,output:Option<u64>)->adaptive::View{
        let s=self.shared.0.lock().unwrap_or_else(|e|e.into_inner());
        s.adaptive.view(&s,owner,output,Instant::now())
    }

    pub(in crate::bigpicture) fn ambient_session_enabled(&self)->bool{
        self.shared.0.lock().unwrap_or_else(|e|e.into_inner()).adaptive.has_session()
    }

    /// Explicit native toggle only; a transient missing readback is never
    /// an implicit On. Recheck the live scope and source inside admission.
    pub(in crate::bigpicture) fn set_ambient_session(&mut self,owner:adaptive::AmbientOwner,
        output:Option<u64>,was_on:bool,ctx:&egui::Context)->bool
    {
        self.set_ambient_session_checked(owner, output, was_on, None, ctx)
    }

    pub(in crate::bigpicture) fn set_qam_ambient_session(&mut self, owner: adaptive::AmbientOwner,
        output: Option<u64>, mode_token: (u64, bool), ctx: &egui::Context) -> bool
    {
        self.set_ambient_session_checked(owner, output, mode_token.1, Some(mode_token), ctx)
    }

    fn set_ambient_session_checked(&mut self, owner: adaptive::AmbientOwner, output: Option<u64>,
        was_on: bool, expected: Option<(u64, bool)>, ctx: &egui::Context) -> bool
    {
        let mut changed=false;
        self.update(Some(ctx),|s|{
            let now=Instant::now();
            if !s.adaptive.owner_live(owner,now)
                || expected.is_some_and(|token| token != s.adaptive.mode_token()) {return;}
            if was_on {
                if s.adaptive.has_session(){
                    s.revoke_adaptive();
                    changed=true;
                }
            }else if !s.adaptive.has_session(){
                let mut policy=std::mem::take(&mut s.adaptive);
                changed=policy.begin(s,owner,output,now);
                s.adaptive=policy;
                if changed {
                    // No pre-opt-in suggested value can issue a write. Burn
                    // any old sample and require two fresh stable samples.
                    s.ambient.invalidate();
                    s.queued.read_ambient=None;
                    s.queued.ambient_permit=None;
                }
            }
            if changed { s.invalidate_light_input(); }
        });
        if changed{ctx.request_repaint();}
        changed
    }

    /// The sole ordinary ROOT post-frame producer. Probe while the Display
    /// page is active, or during the explicitly opted-in launcher session.
    /// No independent device thread, timer or other UI writer.
    pub(in crate::bigpicture) fn ambient_frame(&mut self,owner:Option<adaptive::AmbientOwner>,
        output:Option<u64>,refreshing:bool,display_page:bool,ctx:&egui::Context)
    {
        let Some(owner)=owner else{self.retire_ambient_session();return;};
        if !display_page && !self.ambient_session_enabled(){self.retire_ambient_session();return;}
        let shared=self.shared.clone();
        let mut request=false;
        let mut floor=None;
        self.update(Some(ctx),|s|{
            let now=Instant::now();
            let reset=s.adaptive.foreground(Some(owner),output,now);
            if reset {
                s.cancel_queued_adaptive();
                if !s.adaptive.has_session(){
                    s.ambient.invalidate();
                    s.queued.read_ambient=None;
                    s.queued.ambient_permit=None;
                    s.adaptive.probe=None;
                }
            }
            if !s.adaptive.route_matches(s.light_route_revision)
                || output.is_none() && !refreshing && s.adaptive.has_session(){
                // Real incompatible/unknown/expired output or guardian loss
                // requires another explicit opt-in and fresh stable samples.
                // Only bounded same-watch query refresh pauses in place.
                s.revoke_adaptive();
                s.ambient.invalidate();
                s.queued.read_ambient=None;
                s.queued.ambient_permit=None;
            }
            let mut policy=std::mem::take(&mut s.adaptive);
            if let Some(ticket)=policy.ticket(s,&shared,now){
                let seen=super::display_ergonomics::BacklightReadback{
                    key:&ticket.panel.key,raw:ticket.panel.raw,
                    percent:s.report.light.as_ref().map_or(0,|l|l.percent()),revision:s.light_observation_revision};
                if s.admit_light_readback(seen,ticket.percent){s.queued.adaptive_light=Some(ticket);}
            }
            floor=policy.began();
            request=display_page || policy.has_session();
            s.adaptive=policy;
        });
        if request {
            let _=self.request_ambient_light(ctx);
            if let Some(after)=floor{
                crate::odin_sway::feedback::schedule_nominal_output_feedback(ctx,owner.3,after);
            }else{
                crate::odin_sway::feedback::schedule_display_feedback(ctx,owner.3);
            }
            // Short renewable foreground lease; the existing sensor worker
            // itself retains its 2s sampling and 30s failure throttle.
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }

    pub fn snapshot(&mut self, want_audio: bool, ctx: Option<&egui::Context>) -> SystemStatus {
        self.snapshot_for(want_audio, ctx, SnapshotDemand::Visible).into_status()
    }

    pub(in crate::bigpicture) fn snapshot_saver_power(&mut self, ctx: &egui::Context) -> SaverSnapshot {
        self.snapshot_for(false, Some(ctx), SnapshotDemand::PaintedSaver)
    }

    // An unexpected art/cover exit can precede the ordinary root draw. Rejoin
    // the same full scheduler now, but only if this saver actually deferred it.
    pub(in crate::bigpicture) fn finish_saver_power_snapshot(&mut self, ctx: &egui::Context) -> Option<SystemStatus> {
        let cached = self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).saver_link_cached;
        cached.then(|| self.snapshot(false,Some(ctx)))
    }

    fn snapshot_for(&mut self, want_audio: bool, ctx: Option<&egui::Context>, demand: SnapshotDemand) -> SaverSnapshot {
        let wall = clock::wall_seconds();
        let mut actual = SnapshotDemand::Visible;
        self.update(ctx, |s| {
            let now = Instant::now();
            if !s.active.read_clock
                && !s.active_fast.read_clock
                && wall.is_some_and(|utc| {
                    s.report.clock_wake != Some(crate::odin_resume::recovery::global_wake_epoch())
                        || clock::should_read(utc,
                            s.report.clock.as_ref().map(|c| c.0).zip(s.report.clock_window),
                            s.report.clock_read_at, now)
                })
            {
                s.queued.read_clock = true;
            }
            // Check an explicit recheck before the slow scheduler consumes
            // its pending marker. Everything except hidden periodic link
            // demand keeps the original scheduling and worker path.
            let was_saver = s.saver_link_cached;
            actual = s.queue_snapshot_wifi(demand, now);
            s.queue_snapshot_sysfs(want_audio, was_saver, actual, now);
            s.queue_health_live(now);
            let qam_probe_due = s.qam_audio_owner.as_ref()
                .is_some_and(|(_, lease)| lease.load(Ordering::Acquire))
                && s.qam_pulse_attempt_at.is_none_or(|at| now.saturating_duration_since(at) >= QAM_PULSE_ROUTE_RECHECK)
                && s.report.qam_pulse.as_ref().is_none_or(|proof| !proof.fresh(now)
                    || proof.epoch != host::settings_output_epoch()
                    || now.saturating_duration_since(proof.sampled_at) >= Duration::from_secs(4));
            if want_audio
                && !s.active.read_audio
                && !s.active.read_levels && !s.active_fast.read_levels && !s.queued.read_levels
                && s.active.audio.is_none()
                && s.active_fast.audio.is_none()
                && (s.audio_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(4))
                    || s.audio_retry.is_some_and(|at| now >= at) || qam_probe_due)
            {
                s.queued.read_audio = true;
                s.audio_retry = None;
            }
            s.queue_radio_snapshot(want_audio, now);
            if want_audio
                && !s.active.read_mixer
                && s.active_fast.mixer.is_none()
                && s.mixer_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(4)
                    || (audio_mixer::mono::mixer_stable() && !s.switching()
                        && !s.track_sample_current(t)))
            {
                s.queued.read_mixer = true;
            }
        });
        let (mut status, retry) = {
            let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if !state.current() {
                return SaverSnapshot::Full(SystemStatus { clock: "--:--".into(),
                    secs_until_next_minute: 60, ..Default::default() });
            }
            // The independent worker can publish after scheduling releases
            // the lock. Read the clock under the publication lock: an actual
            // newer sample must not look future-dated against a pre-poll time.
            let now = Instant::now();
            let mut status = state.cached_at(now);
            let clock_age = state.report.clock_read_at
                .and_then(|at| clock::age_remaining(now, at, clock::MAX_AGE));
            let local = state.visible_clock(wall, now);
            status.clock = local.map_or_else(|| "--:--".to_owned(), |(text, _)| text.to_owned());
            status.secs_until_next_minute = wall.map_or(60, |utc| {
                let wall_wait = 60 - utc % 60;
                local.map_or(wall_wait, |(_, until)| wall_wait.min(until - utc))
            });
            // Do not ask a device/service for anything extra. Refresh only
            // the clock worker on a bounded cadence and retire a slow sample.
            let clock_wait = if state.active.read_clock || state.active_fast.read_clock
                || state.queued.read_clock
            {
                clock_age
            } else {
                state.report.clock_read_at
                    .and_then(|at| clock::age_remaining(now, at, clock::RECHECK))
            };
            let audio_wait = want_audio
                .then(|| state.audio_retry.and_then(|at| at.checked_duration_since(now)))
                .flatten();
            let light_wait = state.light_retry.and_then(|at| at.checked_duration_since(now));
            let mixer_expiry = want_audio.then(|| {
                let sample_expiry = state.mixer_at.map(|at| at + MIXER_SAMPLE_VALID);
                let request_expiry = state.queued.qam_mixer_ticket.as_ref()
                    .or(state.active_fast.qam_mixer_ticket.as_ref())
                    .or(state.active.qam_mixer_ticket.as_ref())
                    .map(QamMixerTicket::deadline);
                let route_recheck = state.mixer_at.filter(|at| !state.track_sample_current(*at))
                    .map(|_| now + Duration::from_millis(250));
                [sample_expiry, request_expiry, route_recheck].into_iter().flatten()
                    .filter_map(|at| at.checked_duration_since(now).filter(|wait| !wait.is_zero()))
                    .min()
            }).flatten();
            let network_expiry = [
                state.battery_observation.map(|seen| seen.at + NETWORK_OBSERVATION_VALID),
                state.bluetooth_observation.map(|seen| seen.at + NETWORK_OBSERVATION_VALID),
                state.battery_live.deadline(),
                (!state.bluetooth_mutating()).then(|| state.bluetooth_live.deadline()).flatten(),
                state.radio_observation.map(|seen| seen.at + NETWORK_OBSERVATION_VALID),
                state.wifi_observation.map(|seen| seen.at + WIFI_LINK_VALID),
                state.radio_observation.map(|seen| seen.at + WIFI_LINK_VALID),
                state.network_recheck_at,
            ].into_iter().flatten().filter_map(|at| at.checked_duration_since(now).filter(|left| !left.is_zero())).min();
            let link_retry = state.snapshot_wifi_wakeup(actual,now);
            let hwinfo_retry = (super::HARDWARE.get().is_none()
                && !self.hwinfo_unavailable
                && !RUNTIME_TOUCHSCREEN.load(Ordering::Relaxed))
                .then_some(Duration::from_millis(200));
            let retry = [state.refresh.retry_after(now), audio_wait, light_wait, mixer_expiry,
                network_expiry, link_retry, clock_wait, hwinfo_retry]
                .into_iter()
                .flatten()
                .min();
            (status, retry)
        };
        if let (Some(ctx), Some(delay)) = (ctx, retry) {
            ctx.request_repaint_after(delay);
        }
        if let Some(h) = super::HARDWARE.get() { status.session_label = h.session_label.clone(); }
        status.is_steam_deck = self.is_steam_deck();
        status.touchscreen = self.touchscreen_readback();
        status.has_touchscreen = status.touchscreen.is_detected();
        status.display_ppi = self.display_ppi();
        status.current_output_density = self.current_output_density();
        self.shown_muted = status.volume_muted;
        self.shown_volume = status.volume_percent;
        self.shown_brightness = status.brightness_percent;
        match actual {
            SnapshotDemand::Visible => SaverSnapshot::Full(status),
            SnapshotDemand::PaintedSaver => SaverSnapshot::PowerAndCachedLink(status),
        }
    }

    /// Ignore both cached data and in-flight samples across suspend. The
    /// next visible snapshot will request a fresh read without opening UI.
    pub fn invalidate_status(&self) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        // Workers own active/active_fast until complete(). Once emptied,
        // old jobs cannot publish data or initiate another queued write.
        state.active = Job::default();
        state.active_fast = Job::default();
        state.queued = Job::default();
        state.bt_quick_pending = None;
        state.bt_quick_issue = None;
        state.audio_gen = state.audio_gen.wrapping_add(1);
        state.settings_output_generation=state.settings_output_generation.wrapping_add(1);
        if let Some(old)=state.settings_output_lease.take(){old.retire();}
        state.light_gen = state.light_gen.wrapping_add(1);
        state.light_observation_revision = state.light_observation_revision.wrapping_add(1);
        state.light_route_revision = state.light_route_revision.wrapping_add(1);
        state.retire_ambient();
        state.wifi_scan_epoch = state.wifi_scan_epoch.wrapping_add(1);
        state.audio_at = None;
        state.settings_output_attempt_at = None;
        state.mono_demand.retire();
        state.mono_demand = MonoDemand::default();
        state.settings_audio_yield = false;
        state.audio_retry = None;
        state.light_retry = None;
        state.eager_light_at = None;
        state.radios_at = None;
        state.radio_observation = None;
        state.health_observation = None;
        state.battery_observation = None;
        state.bluetooth_observation = None;
        state.battery_live.revoke(true);
        state.bluetooth_live.revoke(true);
        super::telemetry::invalidate_battery_readback();
        state.wifi_observation = None;
        state.wifi_seen = None;
        state.saver_link_cached = false;
        state.wifi_live_queued = false;
        state.wifi_live_active = None;
        state.wifi_attempt_at = None;
        state.wifi_cutover = None;
        state.retire_network_details_on_wake(Instant::now());
        state.report.default_route_interfaces = None;
        state.bluetooth_cutover = None;
        state.network_recheck_at = None;
        state.mixer_at = None;
        state.mixer_publish_floor = Some(Instant::now());
        state.replace_qam_audio_invocation(None);
        state.network_details_at = None;
        state.unplug_guard.reset();
        state.refresh = Refresh::after_gap();
        state.report = Report::default();
        state.wake.clear();
        if let Some((input, stamp)) = &mut state.resume {
            *stamp = input.stamp();
        }
    }

    pub(in crate::bigpicture) fn request_mono_output(&mut self, ctx: &egui::Context,
        visit: (u64, u64), published: &Controls) -> Option<audio_mixer::mono::PhysicalOutput>
    {
        let mut result = None;
        self.update(Some(ctx), |s| {
            let now = Instant::now();
            s.mono_demand.enter(visit);
            if s.switching() || s.active.audio.is_some() || s.active_fast.audio.is_some() || s.queued.audio.is_some() { return; }
            let output = s.mono_demand.output(visit, published, now);
            let busy = s.active.read_mono_output.is_some() || s.queued.read_mono_output.is_some()
                || s.active.read_audio || s.queued.read_audio || s.active.read_levels || s.queued.read_levels || s.active_fast.read_levels;
            let (read, wait) = s.mono_demand.schedule(visit, now, output.is_some(), busy);
            if let Some(read) = read { s.queued.read_mono_output = Some(read); }
            result = Some((output, wait));
        });
        result.and_then(|(output, wait)| { ctx.request_repaint_after(wait); output })
    }

    /// Recheck the original edge without acquiring, waiting for host I/O or scheduling.
    pub(in crate::bigpicture) fn current_mono_output(&self, visit: (u64, u64), published: &Controls)
        -> Option<audio_mixer::mono::PhysicalOutput>
    {
        let s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if s.shutdown || s.unavailable || !s.current() || s.switching()
            || s.active.audio.is_some() || s.active_fast.audio.is_some() || s.queued.audio.is_some() { return None; }
        s.mono_demand.output(visit, published, Instant::now())
    }

    /// Schedule both due read-only Settings observations within ONE managed
    /// update. Report actual queued/active reads and the current generation
    /// from that lock, not a projection of requested values or a write receipt.
    pub(in crate::bigpicture) fn request_settings_audio(
        &mut self, ctx: &egui::Context, allow_output: bool, mismatch: bool,
        input: Option<(Instant, &audio_mixer::SettingsAudioNode)>, published: &Controls,
    ) -> Option<SettingsAudioReads> {
        let mut result = None;
        self.update(Some(ctx), |s| {
            result = Some(s.queue_settings_audio(Instant::now(), allow_output, mismatch, input, published));
        });
        // Failed/unchanged probes also keep the original bounded cadence;
        // repainting never renews an observation or enqueues a duplicate.
        if let Some((reads, delay)) = result {
            ctx.request_repaint_after(delay);
            Some(reads)
        } else { None }
    }

    pub fn refresh_now(&mut self, ctx: Option<&egui::Context>) {
        self.update(ctx, |s| {
            s.bt_quick_issue = None; // explicit acknowledgement; a live pending action still reports its own result
            if s.health_live_enabled {
                s.battery_live.request();
                s.bluetooth_live.request();
                s.queue_health_live(Instant::now());
                s.queue_forced_wifi_live(Instant::now());
            }
            s.queued.read_sysfs = true;
            s.queued.read_audio = true;
            s.queued.read_radios = true;
            s.queued.read_mixer = true;
        });
    }

    /// Apply updated [`AudioUiPrefs`] immediately in `bp-sys-ctrl` (refreshing the
    /// mtime cache and clamping active hardware volume down if it exceeds the new ceiling).
    pub fn set_audio_prefs(&mut self, prefs: AudioUiPrefs, ctx: &egui::Context) {
        let clean = prefs.sanitized();
        self.update(Some(ctx), |s| {
            #[cfg(test)]
            {
                s.audio_prefs_override = Some(clean);
            }
            if let Some(cache) = s.audio_prefs_cache.as_mut() {
                cache.set_override(clean);
            } else {
                let mut cache = AudioPrefsCache::for_default_path();
                cache.set_override(clean);
                s.audio_prefs_cache = Some(cache);
            }
            let max_master = u16::from(clean.max_safe_volume_pct.min(100));
            if let Some(audio) = &s.report.audio
                && audio.volume > max_master
                && !s.switching()
                && s.queued.audio.is_none()
            {
                s.queued.levels(&audio.current.target, Some(max_master as u8), false);
            }
        });
    }

    pub(in crate::bigpicture) fn publish_qam_audio_scope(&mut self, owner: Option<AudioScope>) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if owner == state.qam_audio_owner.as_ref().filter(|(_, lease)| lease.load(Ordering::Acquire))
            .map(|(scope, _)| *scope)
            && (owner.is_some() || state.qam_audio_owner.is_none())
        {
            return;
        }
        state.replace_qam_audio_invocation(owner.map(|scope| {
            (scope, Arc::new(std::sync::atomic::AtomicBool::new(true)))
        }));
    }

    // The view can revoke this generation without waiting for another render
    // or acquiring the worker mutex when the pane/route is torn down.
    pub(in crate::bigpicture) fn publish_qam_audio_invocation(
        &mut self, scope: AudioScope, visit: Arc<std::sync::atomic::AtomicBool>,
    ) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.qam_audio_owner.as_ref().is_some_and(|(old, lease)| {
            *old == scope && Arc::ptr_eq(lease, &visit)
        }) {
            return;
        }
        state.replace_qam_audio_invocation(Some((scope, visit)));
    }

    pub(in crate::bigpicture) fn publish_qam_mixer_probe_targets(
        &mut self,
        scope: AudioScope,
        visit: Arc<std::sync::atomic::AtomicBool>,
        targets: Vec<MixerProbeTarget>,
        ctx: &egui::Context,
    ) {
        let needs_read = {
            let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            let same_visit = visit.load(Ordering::Acquire)
                && s.qam_audio_owner.as_ref().is_some_and(|(owner, lease)| {
                    *owner == scope && Arc::ptr_eq(lease, &visit) && lease.load(Ordering::Acquire)
                });
            if !same_visit || targets.is_empty() {
                s.qam_mixer_probe_targets = None;
                if !same_visit {
                    s.qam_mixer_probe_dispatched.clear();
                }
                return;
            }
            let changed = s.qam_mixer_probe_targets.as_ref().is_none_or(|(old_scope, old_lease, old_targets)| {
                *old_scope != scope || !Arc::ptr_eq(old_lease, &visit) || *old_targets != targets
            });
            if !changed {
                return;
            }
            s.qam_mixer_probe_targets = Some((scope, Arc::clone(&visit), targets.clone()));
            s.qam_mixer_probe_dispatched != targets
                && !s.active.read_mixer
                && !s.queued.read_mixer
                && !s.mixer_busy()
        };
        if needs_read {
            self.update(Some(ctx), |s| {
                let live = visit.load(Ordering::Acquire)
                    && s.qam_audio_owner.as_ref().is_some_and(|(owner, lease)| {
                        *owner == scope && Arc::ptr_eq(lease, &visit) && lease.load(Ordering::Acquire)
                    });
                if live
                    && s.qam_mixer_probe_targets.as_ref().is_some_and(|(_, _, cur)| *cur == targets)
                    && s.qam_mixer_probe_dispatched != targets
                    && !s.active.read_mixer
                    && !s.queued.read_mixer
                    && !s.mixer_busy()
                {
                    s.qam_mixer_probe_dispatched = targets;
                    s.queued.read_mixer = true;
                }
            });
        }
    }

    // Both gain and mute reach the same identity-bound worker. A numeric ID
    // alone cannot enqueue either operation.
    pub(in crate::bigpicture) fn set_qam_stream_volume_receipted(
        &mut self, mut intent: Intent, drawn_route_revision: u64, ctx: &egui::Context,
    ) -> QamMixerSubmit {
        let mut result = QamMixerSubmit::RejectedStale;
        self.update(Some(ctx), |s| {
            if s.mixer_busy() {
                result = QamMixerSubmit::Busy;
                return;
            }
            let now = Instant::now();
            // The worker can publish a new route between this frame's
            // geometry/input decision and submission under the State lock.
            let Some((mixer, sample)) = s.drawn_track_sample_for(drawn_route_revision, intent.numeric_id(), now) else { return };
            let Some(backend) = mixer.stream_backend else { return };
            let Some((owner, lease)) = s.qam_audio_owner.as_ref() else { return };
            let Some((id, change)) = intent.authorize(Publication {
                backend, owner: Some(*owner), streams: &mixer.streams,
            }) else { return };
            let Some(stream) = mixer.streams.iter().find(|stream| stream.stream_id == id) else { return };
            let Some(original) = stream.pulse_receipt else { return };
            let endpoint = QamMixerEndpoint::Track {
                id: id.to_owned(), original, app_identity: stream.app_identity.clone(),
            };
            let Some(before) = endpoint.observe(mixer) else { return };
            intent.bind_owner_lease(Arc::clone(lease));
            let max_safe_volume_pct = s.live_audio_prefs().max_safe_volume_pct;
            // Keep the exact proposal on the ticket. The command path still
            // enforces the configured peak ceiling on every native channel;
            // its verified vector, not this request, determines the result.
            result = s.admit_qam_mixer(
                MixerRequest::QamStreamVolume { intent, max_safe_volume_pct },
                endpoint, change, before, sample, now,
            );
        });
        result
    }

    pub fn set_mic_mute(&mut self, source_id: &str, muted: bool, ctx: &egui::Context) {
        let source_id = source_id.to_owned();
        self.update(Some(ctx), |s| {
            if s.mixer_busy() { return; }
            if let Some((mixer, _)) = s.fresh_mixer_sample(Instant::now())
                && mixer.mic_source_id.as_deref() == Some(source_id.as_str())
                && let Some(target) = mixer.verified_mic_target().cloned()
            {
                s.queued.mixer = Some(MixerRequest::MicMute { target, muted });
            }
        });
    }

    pub(in crate::bigpicture) fn set_qam_mic_gain(
        &mut self, expected: &Target, source_id: &str, volume_pct: u8, ctx: &egui::Context,
    ) -> bool {
        self.set_qam_mic_gain_receipted(expected, source_id, volume_pct, ctx)
            .accepted_request_id().is_some()
    }

    pub(in crate::bigpicture) fn set_qam_mic_gain_receipted(
        &mut self, expected: &Target, source_id: &str, volume_pct: u8, ctx: &egui::Context,
    ) -> QamMixerSubmit {
        self.set_qam_mic_operation(expected, source_id, Some(volume_pct), None, ctx)
    }

    pub(in crate::bigpicture) fn set_qam_mic_mute_receipted(
        &mut self, expected: &Target, source_id: &str, muted: bool, ctx: &egui::Context,
    ) -> QamMixerSubmit {
        self.set_qam_mic_operation(expected, source_id, None, Some(muted), ctx)
    }

    fn set_qam_mic_operation(
        &mut self, expected: &Target, source_id: &str,
        gain: Option<u8>, mute: Option<bool>, ctx: &egui::Context,
    ) -> QamMixerSubmit {
        let mut result = QamMixerSubmit::RejectedStale;
        self.update(Some(ctx), |s| {
            if s.mixer_busy() {
                result = QamMixerSubmit::Busy;
                return;
            }
            let now = Instant::now();
            let Some((mixer, sample)) = s.fresh_mixer_sample(now) else { return };
            if !matches!(expected, Target::Wire { .. }) { return; }
            let endpoint = QamMixerEndpoint::Microphone {
                target: expected.clone(), source_id: source_id.to_owned(),
            };
            let Some(before) = endpoint.observe(mixer) else { return };
            let (request, change) = match (gain, mute, before) {
                (Some(pct), None, (Some(_), _)) => {
                    let volume_pct = pct.min(audio_mixer::MAX_VOLUME_PCT);
                    (MixerRequest::MicGain { target: expected.clone(), volume_pct },
                     TrackChange::Volume(volume_pct))
                }
                (None, Some(next), (_, Some(was))) if next != was => {
                    (MixerRequest::MicMute { target: expected.clone(), muted: next },
                     TrackChange::Mute { was, set: next })
                }
                _ => return,
            };
            result = s.admit_qam_mixer(request, endpoint, change, before, sample, now);
        });
        result
    }

    pub fn set_mic_gain(&mut self, source_id: &str, volume_pct: u8, ctx: &egui::Context) {
        let source_id = source_id.to_owned();
        let clamped = volume_pct.min(super::audio_mixer::MAX_VOLUME_PCT);
        self.update(Some(ctx), |s| {
            if s.mixer_busy() { return; }
            if let Some((mixer, _)) = s.fresh_mixer_sample(Instant::now())
                && mixer.mic_source_id.as_deref() == Some(source_id.as_str())
                && let Some(target) = mixer.verified_mic_target().cloned()
            {
                s.queued.mixer = Some(MixerRequest::MicGain { target, volume_pct: clamped });
            }
        });
    }

    pub fn set_default_source(&mut self, source_id: &str, ctx: &egui::Context) {
        let source_id = source_id.to_owned();
        self.update(Some(ctx), |s| {
            if s.mixer_busy() { return; }
            // A passive probe started before the route change cannot resurrect it.
            s.mixer_publish_floor = Some(Instant::now());
            if let Some(mixer) = s.report.mixer.as_mut() {
                mixer.mic_target = None;
                mixer.mic_source_id = None;
                mixer.mic_volume_pct = None;
                mixer.mic_muted = None;
            }
            s.queued.mixer = Some(MixerRequest::DefaultSource { source_id });
        });
    }

    pub fn set_bt_audio_profile(
        &mut self,
        card_name: &str,
        profile_name: &str,
        ctx: &egui::Context,
    ) {
        let card_name = card_name.to_owned();
        let profile_name = profile_name.to_owned();
        self.update(Some(ctx), |s| {
            if s.mixer_busy() { return; }
            s.mixer_publish_floor = Some(Instant::now());
            if let Some(mixer) = s.report.mixer.as_mut() {
                mixer.mic_target = None;
                mixer.mic_source_id = None;
                mixer.mic_volume_pct = None;
                mixer.mic_muted = None;
            }
            s.retire_track_route(Instant::now());
            s.queued.mixer = Some(MixerRequest::SetCardProfile {
                card_name,
                profile_name,
            });
            s.queued.read_audio = true;
        });
    }

    /// Switch away from `unplugged` to the preferred surviving fallback audio output
    /// (built-in speakers first, then any remaining output).
    pub fn select_fallback_output(&mut self, ctx: &egui::Context) -> bool {
        let mut switched = false;
        self.update(Some(ctx), |s| {
            if let Some(audio) = &s.report.audio
                && let Some(fallback) = select_fallback_audio_output(&audio.current.target, &audio.outputs)
                && s.active.audio.is_none()
                && s.active_fast.audio.is_none()
                && s.queued.audio.is_none()
            {
                let from = audio.current.target.clone();
                let to = fallback.target.clone();
                s.queued.audio = Some(if is_preferred_internal_audio(fallback) {
                    let ceiling = s.live_audio_prefs().max_safe_volume_pct;
                    Request::SpeakerFallback { from, to, ceiling }
                } else {
                    Request::Switch { from, to }
                });
                s.retire_track_route(Instant::now());
                switched = true;
            }
        });
        switched
    }

    /// Read-only and throttled. Call only while displaying the Internet
    /// details panel; no rescan, radio change, auto-connect or proxy mutation.
    pub(crate) fn refresh_network_details(&mut self, ctx: &egui::Context) {
        self.refresh_network_details_for_visit(ctx, None);
    }

    /// Details admits only samples strictly newer than its opening. Do not
    /// let the root page's most recent receipt suppress the first read of a
    /// new visit. The same worker remains single-flight across page changes.
    pub(crate) fn refresh_network_details_for_visit(&mut self, ctx: &egui::Context, opened: Option<Instant>) {
        self.refresh_network_details_at(ctx, opened, Instant::now());
    }

    fn refresh_network_details_at(
        &mut self, ctx: &egui::Context, opened: Option<Instant>, now: Instant,
    ) -> Duration {
        let mut repaint = WIFI_DETAIL_RECHECK;
        self.update(Some(ctx), |s| {
            let remaining = s.network_details_at
                .filter(|at| opened.is_none_or(|visit| *at > visit))
                .map_or(Duration::ZERO, |at|
                    WIFI_DETAIL_RECHECK.saturating_sub(now.saturating_duration_since(at)));
            if !remaining.is_zero() {
                repaint = remaining;
                return;
            }
            if !s.unavailable && s.active.wifi.is_none() && s.queued.wifi.is_none()
                && s.active.radio.is_none() && s.queued.radio.is_none()
                && !s.active.read_wifi && !s.queued.read_wifi
                && s.network_readback(now).0.wifi == Wifi::Connected
            {
                s.queued.read_wifi = true;
            }
            // Pending worker completion also wakes the registered Context.
            // An actively queued read is not a reason for immediate repaint.
        });
        ctx.request_repaint_after(repaint);
        repaint
    }

    /// Only visible Steam Game Mode Internet panels queue this passive read;
    /// the UI never runs a device query or borrows the wireless cache.
    pub(crate) fn refresh_ethernet_details(&mut self, ctx: &egui::Context) {
        self.refresh_ethernet_details_for_visit(ctx, None);
    }

    pub(crate) fn refresh_ethernet_details_for_visit(&mut self, ctx: &egui::Context, opened: Option<Instant>) {
        self.update(Some(ctx), |s| s.queue_ethernet_details(opened, Instant::now()));
        ctx.request_repaint_after(ETHERNET_RECHECK);
    }

    /// Existing slow worker, visible Network Details or Aurora Default
    /// Internet summary only. Global routing reads have no dependency on
    /// Wi-Fi radio state or Ethernet selection.
    pub(crate) fn refresh_default_route_details(&mut self, ctx: &egui::Context) {
        self.update(Some(ctx), |s| {
            if !s.unavailable && !s.wifi_mutating()
                && !s.active.read_default_interfaces && !s.queued.read_default_interfaces
                && s.report.default_route_interfaces.as_ref().is_none_or(|(_, stamp)|
                    s.wifi_cutover.is_some_and(|edge| !stamp.follows(edge))
                    || s.network_details_wake_floor.is_some_and(|floor| !stamp.new_detail_after(floor))
                    || stamp.at.elapsed() >= ETHERNET_RECHECK)
            {
                s.queued.read_default_interfaces = true;
            }
        });
        ctx.request_repaint_after(ETHERNET_RECHECK);
    }

    pub fn scan_wifi(&mut self, ctx: &egui::Context) {
        self.update(Some(ctx), |s| {
            if s.active.wifi.is_none() && s.queued.wifi.is_none() {
                s.report.wifi_status = None;
                s.queued.wifi = Some(WifiRequest::Scan);
            }
        });
    }

    pub(crate) fn connect_hidden_wifi(
        &mut self, ssid: String, psk: Option<String>, security: WifiSecurity, ctx: &egui::Context,
    ) -> Result<u64, &'static str> {
        let mut result = Err("Unavailable");
        self.update(Some(ctx), |s| result = s.admit_hidden_wifi(ssid, psk, security));
        result
    }

    pub(crate) fn connect_wifi_ap(
        &mut self,
        epoch: u64,
        bssid: &str,
        ssid: &str,
        security: WifiSecurity,
        psk: Option<String>,
        retry_ticket: Option<u64>,
        ctx: &egui::Context,
    ) -> Result<u64, &'static str> {
        let mut result = Err("Unavailable");
        self.update(Some(ctx), |s| {
            if let Err(reason) = s.wifi_join_gate() {
                result = Err(reason);
                return;
            }
            let live = s.report.wifi.as_ref().and_then(|scan| {
                let device = scan.scan_device.clone()?;
                let row = scan.exact_ap(bssid)?;
                (s.wifi_scan_epoch == epoch && row.ssid == ssid && row.security == security
                    && validate_wifi_ssid(ssid).is_ok()).then(|| WifiAp {
                        device, bssid: row.bssid.clone(), ssid: row.ssid.clone(),
                        security, saved_uuid: row.saved_uuid.clone(),
                    })
            });
            let Some(ap) = live else {
                result = Err("Wi-Fi access point changed. Scan and select it again.");
                return;
            };
            if let Some(ticket) = retry_ticket {
                let now = Instant::now();
                if psk.is_none() || !s.saved_retry_matches(ticket, &ap, now) {
                    result = Err("Wi-Fi access point changed. Scan and select it again.");
                    return;
                }
            }
            result = Ok(s.queue_wifi_join(WifiRequest::ConnectAp {
                ap, psk, manual_retry: retry_ticket.is_some(),
            }));
        });
        result
    }

    pub fn reconnect_saved_wifi(&mut self, uuid: String, ctx: &egui::Context) {
        if !is_valid_nmcli_uuid(&uuid) {
            return;
        }
        self.update(Some(ctx), |s| {
            if s.active.wifi.is_none() && s.queued.wifi.is_none() {
                s.report.wifi_status = None;
                s.queued.wifi = Some(WifiRequest::ReconnectSaved { uuid });
                s.queued.read_sysfs = true;
            }
        });
    }

    pub fn forget_saved_wifi(&mut self, uuid: String, ctx: &egui::Context) {
        if !is_valid_nmcli_uuid(&uuid) {
            return;
        }
        self.update(Some(ctx), |s| {
            let target_active = s
                .report
                .wifi
                .as_ref()
                .is_some_and(|w| w.saved.iter().any(|p| p.uuid == uuid && p.active));
            if s.report.radios.is_some_and(|r| r.ssh_active) && target_active {
                s.report.radio_error = RadioError::SshSessionActive;
                s.report.wifi_status = Some("Blocked while an SSH session is active".into());
                return;
            }
            if s.active.wifi.is_none() && s.queued.wifi.is_none() {
                s.report.wifi_status = None;
                s.queued.wifi = Some(WifiRequest::ForgetSaved { uuid });
                s.queued.read_sysfs = true;
            }
        });
    }

    pub(crate) fn disconnect_wifi(&mut self, seen: u64, ctx: &egui::Context) -> bool {
        let mut queued = false;
        self.update(Some(ctx), |s| queued = s.admit_wifi_disconnect(seen, Instant::now()));
        queued
    }

    pub fn unmute(&mut self, output: &Output, seen: u16, ctx: &egui::Context) {
        self.update(Some(ctx), |s| {
            if s.active.audio.is_none()
                && s.active_fast.audio.is_none()
                && s.queued.audio.is_none()
                && s.report.audio.as_ref().is_some_and(|a| a.current == *output && a.muted && a.volume == seen)
            {
                s.queued.audio = Some(Request::Unmute { target: output.target.clone(), seen });
            } else {
                s.report.audio_error = true;
            }
        });
    }

    pub fn set_levels(&mut self, output: &Output, volume: Option<u8>, mute: bool, ctx: &egui::Context) {
        if volume.is_none() && !mute {
            return;
        }
        let shown_muted = self.shown_muted;
        let shown_volume = self.shown_volume;
        self.update(Some(ctx), |s| {
            if !s.switching() && !s.qam_output_busy()
                && !matches!(s.queued.audio, Some(Request::Unmute { .. }))
                && !matches!(s.active.audio, Some(Request::Unmute { .. }))
                && !matches!(s.active_fast.audio, Some(Request::Unmute { .. }))
                && s.report.audio.as_ref().is_some_and(|a| a.current.target == output.target)
            {
                // A read may finish between drawing the slider and enqueue.
                // Compare the effective level, including pending steps.
                if volume.is_some() && shown_volume.is_some() && s.cached().volume_percent != shown_volume {
                    s.report.audio_error = true;
                    return;
                }
                // A volume step made while muted must never become an audible
                // step if the mute fails or an external mixer unmutes first.
                s.queued.require_muted |= shown_muted || s.report.audio.as_ref().is_some_and(|a| a.muted)
                    || matches!(s.active.audio, Some(Request::Levels { mute: true, .. }))
                    || matches!(s.active_fast.audio, Some(Request::Levels { mute: true, .. }));
                let ceil = s.live_audio_prefs().max_safe_volume_pct;
                let clamped_vol = volume.map(|v| {
                    audio_mixer::clamp_volume_to_ceiling(u16::from(v), ceil).min(100)
                });
                s.queued.levels(&output.target, clamped_vol, mute);
            } else {
                s.report.audio_error = true;
            }
        });
    }

    pub(in crate::bigpicture) fn set_qam_output_volume(
        &mut self, route: u64, output: &Output, seen: u16, muted: bool, volume: u8,
        ctx: &egui::Context,
    ) -> Result<QamOutputKey, QamOutputOutcome> {
        let mut result = Err(QamOutputOutcome::Stale);
        self.update(Some(ctx), |s| {
            let ceiling = s.live_audio_prefs().max_safe_volume_pct;
            let clamped = audio_mixer::clamp_volume_to_ceiling(u16::from(volume), ceiling).min(100);
            let action = Request::Levels { target: output.target.clone(), volume: Some(clamped), mute: false };
            result = s.admit_qam_output(route, output, output, Some((seen, muted)), action, Instant::now());
        });
        result
    }

    pub(in crate::bigpicture) fn switch_qam_output(
        &mut self, route: u64, current: &Output, next: &Output, ctx: &egui::Context,
    ) -> Result<QamOutputKey, QamOutputOutcome> {
        if current.target == next.target { return Err(QamOutputOutcome::Stale); }
        let mut result = Err(QamOutputOutcome::Stale);
        self.update(Some(ctx), |s| {
            result = s.admit_qam_switch(route, current, next, Instant::now());
        });
        result
    }

    pub fn switch_output(&mut self, current: &Output, next: &Output, ctx: &egui::Context) {
        self.update(Some(ctx), |s| {
            if s.active.audio.is_none()
                && s.active_fast.audio.is_none()
                && s.queued.audio.is_none()
                && s.report.audio.as_ref().is_some_and(|a| a.current == *current && a.outputs.contains(next))
                && current.target != next.target
            {
                s.retire_track_route(Instant::now());
                s.queued.audio = Some(Request::Switch { from: current.target.clone(), to: next.target.clone() });
            } else {
                s.report.audio_error = true;
            }
        });
    }

    pub(crate) fn set_light_from_readback(&mut self,
        seen: super::display_ergonomics::BacklightReadback<&Backlight>, percent: u8, ctx: &egui::Context) -> bool
    {
        let mut admitted = false;
        self.update(Some(ctx), |s| {
            admitted = s.admit_manual_light_readback(seen, percent);
        });
        admitted
    }

    pub fn set_light(&mut self, key: &Backlight, percent: u8, ctx: &egui::Context) {
        let shown = self.shown_brightness;
        self.update(Some(ctx), |s| {
            if s.manual_light_blocked() {
                return; // wait for actual readback; never replay a held step
            }
            let requested = percent.clamp(5, 100);
            if let Some(light) = s.report.light.as_ref().filter(|l| l.writable && l.id.max > 0 && l.id == *key) {
                if shown.is_some() && s.cached().brightness_percent != shown {
                    s.report.light_error = true;
                    return;
                }
                if key.raw_target(requested) == light.raw {
                    return;
                }
                let replacing = s.queued.adaptive_light.is_some();
                s.revoke_adaptive();
                s.queued.light = Some((key.clone(), requested));
                s.queued.light_seen_raw = None; // existing physical-key path
                if replacing {s.queued.light_queued_at=Some(Instant::now());}
            } else {
                s.report.light_error = true;
            }
        });
    }

    fn queue_radio(&mut self, req: RadioRequest, with_receipt: bool, ctx: &egui::Context)
        -> Result<Option<u64>, RadioError>
    {
        let mut result = Err(RadioError::Unavailable);
        self.update(Some(ctx), |s| {
            result = s.admit_radio(req, with_receipt, Instant::now());
            if !with_receipt && let Err(reason) = result {
                s.report.radio_error = reason;
            }
        });
        result
    }

    pub fn set_wifi(&mut self, enable: bool, ctx: &egui::Context) {
        let _ = self.queue_radio(RadioRequest::Wifi(enable), false, ctx);
    }

    pub fn set_bluetooth(&mut self, enable: bool, ctx: &egui::Context) {
        let _ = self.queue_radio(RadioRequest::Bluetooth(enable), false, ctx);
    }

    pub fn set_airplane_mode(&mut self, enable: bool, ctx: &egui::Context) {
        let _ = self.queue_radio(RadioRequest::Airplane(enable), false, ctx);
    }

    pub(in crate::bigpicture) fn set_qam_airplane(&mut self, enable: bool, ctx: &egui::Context) -> Result<u64, RadioError> {
        self.queue_radio(RadioRequest::Airplane(enable), true, ctx)?.ok_or(RadioError::Unconfirmed)
    }

    pub(in crate::bigpicture) fn set_qam_wifi(&mut self, enable: bool, ctx: &egui::Context) -> Result<u64, RadioError> {
        self.queue_radio(RadioRequest::Wifi(enable), true, ctx)?.ok_or(RadioError::Unconfirmed)
    }

    pub(in crate::bigpicture) fn set_qam_bluetooth(&mut self, enable: bool, ctx: &egui::Context) -> Result<u64, RadioError> {
        self.queue_radio(RadioRequest::Bluetooth(enable), true, ctx)?.ok_or(RadioError::Unconfirmed)
    }

    /// One explicitly selected, bounded and owner-bound BlueZ quick connect.
    pub fn quick_connect_bluetooth(&mut self, adapter: &str, mac: Option<&str>, ctx: &egui::Context) -> bool {
        self.start_bt_quick_connect(adapter, mac, None, ctx)
    }

    pub(in crate::bigpicture) fn connect_painted_bluetooth(&mut self,
        target: super::bluez_manager::BtDeviceWitness, at: Instant,
        current_owner: impl Fn() -> bool + Send + Sync + 'static, ctx: &egui::Context) -> bool {
        let adapter = target.adapter.clone();
        let mac = target.mac.clone();
        let painted = PaintedBtConnect { target, at, current_owner: Box::new(current_owner) };
        if !painted.permits(&painted.target, Instant::now()) { return false; }
        self.start_bt_quick_connect(&adapter, Some(&mac), Some(painted), ctx)
    }

    fn start_bt_quick_connect(&mut self, adapter: &str, mac: Option<&str>,
        painted: Option<PaintedBtConnect>, ctx: &egui::Context) -> bool {
        use super::bluez_manager;
        if !bluez_manager::is_valid_hci_adapter(adapter) { return false; }
        let mac = match mac {
            Some(mac) => match build_hci_quick_connect_cmd(adapter, mac) {
                Ok(cmd) => Some(cmd.args[1].clone()),
                Err(_) => return false,
            },
            None => None,
        };
        let mut ticket = None;
        self.update(Some(ctx), |state| ticket = state.admit_bt_quick(Instant::now()));
        let Some(id) = ticket else { return false; };
        let wake = ctx.clone();
        let shared = Arc::clone(&self.shared);
        let adapter = adapter.to_owned();
        let started = std::thread::Builder::new().name("bp-bt-quick-conn".into()).spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt.block_on(run_bt_quick_connect(&shared, id, &adapter, mac.as_deref(), painted.as_ref())),
                Err(_) => Err(BtQuickIssue::Unavailable),
            };
            let mut state = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.finish_bt_quick(id, result, Instant::now()) {
                if !state.wake.contains(&wake) { state.wake.push(wake.clone()); }
                shared.1.notify_all();
                drop(state);
                wake.request_repaint_of(egui::ViewportId::ROOT);
            }
        }).is_ok();
        if !started {
            self.update(Some(ctx), |state| { state.finish_bt_quick(id, Err(BtQuickIssue::Unavailable), Instant::now()); });
        }
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        started
    }

    #[cfg(test)]
    pub(crate) fn offline_test_monitor() -> Self {
        // Keep the default monitor intact: struct update would move its shared state out of a Drop type.
        let mut monitor = Self::default();
        monitor.started = true;
        monitor
    }

    #[cfg(test)]
    pub(crate) fn seed_offline_network_details(
        &self,
        wifi: Wifi,
        readback: Option<ScopedWifiReadback>,
        defaults: Option<[Option<String>; 2]>,
        at: Instant,
        generation: u64,
    ) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = NetworkObservation { generation, at };
        s.network_generation = generation;
        s.refresh.last = Some(at);
        s.report.health.wifi = wifi;
        s.wifi_observation = Some(stamp);
        s.report.wifi_route_details = readback.map(|group| (group, stamp));
        s.network_details_at = Some(at);
        s.report.default_route_interfaces = defaults.map(|interfaces| (interfaces.map(DefaultRoute::from), stamp));
    }

    #[cfg(test)]
    pub(crate) fn offline_wifi_refresh_at(
        &mut self, ctx: &egui::Context, visit: Option<Instant>, now: Instant, take: bool,
    ) -> (bool, bool, Duration) {
        let delay = self.refresh_network_details_at(ctx, visit, now);
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if take && s.queued.read_wifi && s.active.empty() { s.next_slow(); }
        (s.active.read_wifi, s.queued.read_wifi, delay)
    }

    #[cfg(test)]
    pub(crate) fn complete_queued_offline_wifi_details(
        &self, sampled_at: Instant, finished_at: Instant, value: Option<ScopedWifiReadback>,
    ) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        assert!(s.active.read_wifi);
        let generation = s.active.network_generation;
        let stamp = NetworkObservation { generation, at: sampled_at };
        s.complete(Report { network_generation: generation,
            wifi_route_details: value.map(|group| (group, stamp)),
            wifi_read_finished: Some(finished_at), ..Report::default() });
    }

    #[cfg(test)]
    pub(crate) fn offline_ethernet_owners(&self, visit: Option<Instant>, at: Instant, take: bool) -> (bool, bool) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        s.queue_ethernet_details(visit, at);
        if take && s.queued.read_ethernet && !s.active.read_ethernet { s.next_slow(); }
        (s.active.read_ethernet, s.queued.read_ethernet)
    }

    #[cfg(test)]
    pub(crate) fn complete_offline_ethernet(&self, sampled_at: Instant, value: Option<EthernetReadback>) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        assert!(s.active.read_ethernet);
        let generation = s.active.network_generation;
        s.complete(Report { network_generation: generation,
            ethernet_readback: Some((value, NetworkObservation { generation, at: sampled_at })),
            ..Report::default() });
    }

    #[cfg(test)]
    pub(crate) fn complete_offline_wifi_details(
        &self, generation: u64, started: Instant, delivered: Instant,
        group: Option<ScopedWifiReadback>, wired: Option<EthernetReadback>,
    ) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        s.network_generation = s.network_generation.max(generation);
        let stamp = NetworkObservation { generation, at: started };
        let job = Job { read_wifi: true, read_ethernet: wired.is_some(),
            network_generation: generation, ..Job::default() };
        let report = Report {
            network_generation: generation,
            wifi_route_details: group.map(|group| (group, stamp)),
            wifi_read_finished: Some(delivered),
            ethernet_readback: wired.map(|wired| (Some(wired), stamp)),
            ..Default::default()
        };
        s.complete_job(job, report, None);
    }

    #[cfg(test)]
    pub(crate) fn queued_network_reads(&self) -> (bool, bool, bool) {
        let s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        (s.queued.read_default_interfaces, s.queued.read_wifi, s.queued.wifi.is_some())
    }

    #[cfg(test)]
    pub(crate) fn clear_offline_default_route_observation(&self) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        s.report.default_route_interfaces = None;
    }

    #[cfg(test)]
    pub(crate) fn age_offline_default_route_observation(&self, age: Duration) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, stamp)) = s.report.default_route_interfaces.as_mut() {
            if let Some(earlier) = stamp.at.checked_sub(age) {
                stamp.at = earlier;
            } else {
                s.report.default_route_interfaces = None;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn complete_offline_default_route_read(
        &self,
        interfaces: [Option<String>; 2],
        at: Instant,
    ) -> (bool, bool) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let (job, audio_gen, light_gen) = s.next_slow();
        let (read_default, read_wifi) = (job.read_default_interfaces, job.read_wifi);
        let report = Report {
            network_generation: job.network_generation,
            default_route_interfaces: read_default.then(|| (
                interfaces.map(DefaultRoute::from),
                NetworkObservation { generation: job.network_generation, at },
            )),
            ..Report::default()
        };
        s.complete_slow(report, audio_gen, light_gen);
        (read_default, read_wifi)
    }

    #[cfg(test)]
    pub(crate) fn seed_offline_connected_card(
        &self, scan: Vec<WifiNetwork>, peer: Option<&str>, activation: u64,
    ) -> SystemStatus {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let at = Instant::now();
        let generation = state.network_generation.wrapping_add(1);
        state.network_generation = generation;
        let stamp = NetworkObservation { generation, at };
        state.refresh.last = Some(at);
        state.report.health.wifi = Wifi::Connected;
        state.wifi_observation = Some(stamp);
        state.radio_observation = Some(stamp);
        // Read-only Details must coexist with a protected SSH session; the
        // original destructive disconnect admission must still be absent.
        state.report.radios = Some(Radios { wifi: RadioState::On, ssh_active: true, ..Radios::default() });
        let link = super::net_diag::WifiLinkIdentity {
            device: "wlan-fixture".into(), device_path: "/org/freedesktop/NetworkManager/Devices/4".into(),
            activation_path: format!("/org/freedesktop/NetworkManager/ActiveConnection/{activation}"),
        };
        let scan_device = WifiScanDevice { name: link.device.clone(), object: link.device_path.clone() };
        let snapshot = WifiSnapshot { networks: scan, scan_device: Some(scan_device),
            detail: Some(WifiConnectionDetail { device: link.device.clone(), ..Default::default() }),
            ..Default::default() };
        let report = Report { wifi: Some(snapshot), network_generation: generation,
            wifi_disconnect_target: Some((WifiDisconnectTarget { owner: ":1.22".into(), link,
                ap: format!("/org/freedesktop/NetworkManager/AccessPoint/{activation}"),
                read_only_peer: peer.map(str::to_owned) }, stamp)), ..Report::default() };
        let job = Job { read_wifi: true, network_generation: generation, ..Job::default() };
        state.complete_job(job, report, None);
        state.cached_at(Instant::now())
    }

    #[cfg(test)]
    pub(crate) fn execute_offline_default_fixture(&self, case: u8, generation: u64) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let job = Job {
            read_default_interfaces: true, network_generation: generation, ..Job::default()
        };
        let report = host::w52_cold_route_tests::m29yr_execute_default_fixture(&job, case);
        state.complete_job(job, report, None);
    }

    #[cfg(test)]
    pub(crate) fn offline_cached_at(&self, now: Instant) -> SystemStatus {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).cached_at(now)
    }

    #[cfg(test)]
    pub(crate) fn retire_offline_network_details_on_wake(&self, at: Instant) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        s.retire_network_details_on_wake(at);
        s.report.default_route_interfaces = None;
    }

    #[cfg(test)]
    pub(crate) fn inject_offline_default_route_report(
        &self,
        generation: u64,
        interfaces: [Option<String>; 2],
        at: Instant,
    ) {
        let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let job = Job {
            read_default_interfaces: true,
            network_generation: generation,
            ..Job::default()
        };
        let report = Report {
            network_generation: generation,
            default_route_interfaces: Some((interfaces.map(DefaultRoute::from), NetworkObservation { generation, at })),
            ..Report::default()
        };
        s.complete_job(job, report, None);
    }
}

/// Validates that `adapter` is strictly `hci*` and `mac` is a valid Bluetooth MAC,
/// returning a guarded `bluetoothctl connect <MAC>` argv command. Never touches Wi-Fi.
pub(crate) fn build_hci_quick_connect_cmd(
    adapter: &str,
    mac: &str,
) -> Result<super::bluez_manager::ArgvCommand, super::bluez_manager::BluezError> {
    use super::bluez_manager;
    if !bluez_manager::is_valid_hci_adapter(adapter) {
        return Err(bluez_manager::BluezError::InvalidAdapter(adapter.to_owned()));
    }
    let cmd = bluez_manager::build_connect_cmd(mac)?;
    bluez_manager::validate_safe_radio_command(&cmd, &[])?;
    Ok(cmd)
}

#[test]
fn w53_m33f_bt_quick_connect_single_flight_bound_witness_and_sticky_receipt() {
    use super::bluez_manager::{BluetoothAdapterState, BluetoothDeviceInfo, BluetoothDeviceKind, BtDeviceWitness, BtNativeFailure};
    let mut device = BluetoothDeviceInfo { mac:"02:00:00:00:00:02".into(), name:"Synthetic".into(),
        kind:BluetoothDeviceKind::Audio, paired:true, connected:false, rssi:None, battery_pct:None };
    let mut witness = BtDeviceWitness { owner:":1.7".into(), adapter:"hci0".into(),
        adapter_address:"02:00:00:00:00:01".into(), path:"/org/bluez/hci0/dev_02_00_00_00_00_02".into(),
        mac:device.mac.clone(), address_type:"public".into(), paired:true, connected:false };
    let controller = BluetoothAdapterState { powered:true, ..Default::default() };
    let selected = |device: &BluetoothDeviceInfo, witness: &[BtDeviceWitness]| {
        quick_connect_witness("hci0", None, controller, std::slice::from_ref(device), witness)
    };
    assert_eq!(selected(&device, std::slice::from_ref(&witness)), Ok(witness.clone()));
    assert_eq!(quick_connect_witness("hci0", None, controller, &[], &[]), Err(BtQuickIssue::NoCandidate));
    assert_eq!(selected(&device, &[]), Err(BtQuickIssue::TargetChanged));
    assert_eq!(selected(&device, &[witness.clone(), witness.clone()]), Err(BtQuickIssue::TargetChanged));
    witness.paired = false; // pairing lost between visible device row and witness
    assert_eq!(selected(&device, std::slice::from_ref(&witness)), Err(BtQuickIssue::TargetChanged));
    assert_eq!(selected(&device, std::slice::from_ref(&witness)).unwrap_err().radio(), RadioError::Unconfirmed);
    device.paired = false;
    assert_eq!(quick_connect_witness("hci0", Some(&device.mac), controller,
        std::slice::from_ref(&device), std::slice::from_ref(&witness)), Err(BtQuickIssue::TargetChanged));
    assert_eq!(selected(&device, std::slice::from_ref(&witness)), Err(BtQuickIssue::NoCandidate));
    device.paired = true; device.connected = true; witness.paired = true; witness.connected = true;
    assert_eq!(selected(&device, std::slice::from_ref(&witness)), Err(BtQuickIssue::NoCandidate));
    assert_eq!(quick_connect_witness("hci0", Some(&device.mac), controller,
        std::slice::from_ref(&device), std::slice::from_ref(&witness)), Ok(witness.clone()));
    assert_eq!(BtQuickIssue::from(BtNativeFailure::TimedOut), BtQuickIssue::TimedOut);
    assert_eq!(BtQuickIssue::from(BtNativeFailure::TargetChanged), BtQuickIssue::TargetChanged);
    assert_eq!(BtQuickIssue::from(BtNativeFailure::Failed), BtQuickIssue::Failed);

    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    let timeout = rt.block_on(drive_bt_quick_connect(&|| true, Duration::from_millis(1), std::future::pending()));
    assert_eq!(timeout, Err(BtQuickIssue::TimedOut));
    let cancelled = rt.block_on(drive_bt_quick_connect(&|| false, Duration::from_secs(1), async { panic!("retired operation") }));
    assert_eq!(cancelled, Err(BtQuickIssue::TargetChanged));

    for issue in [BtQuickIssue::NoCandidate, BtQuickIssue::TargetChanged,
        BtQuickIssue::TimedOut, BtQuickIssue::Failed, BtQuickIssue::Unavailable] {
        let mut monitor = SystemMonitor::offline_test_monitor();
        let mut state = monitor.shared.0.lock().unwrap();
        let now = Instant::now();
        state.queued.read_radios = true;
        let (old_read, ag, lg) = state.next_slow();
        let old = state.admit_bt_quick(now).unwrap();
        assert!(state.admit_bt_quick(now).is_none());
        assert!(state.cached().controls.pending_radio && state.bluetooth_mutating());
        assert!(state.admit_radio(RadioRequest::Bluetooth(false), false, now).is_err());
        assert!(state.finish_bt_quick(old, Err(issue), now));
        let view = state.cached().controls;
        assert_eq!(view.radio_error, issue.radio());
        assert_eq!(view.quick_connect_note(), Some(issue.note()));
        assert!(!view.pending_radio);
        state.complete_slow(Report { network_generation:old_read.network_generation,
            radios:Some(Radios::default()), radio_sampled_at:Some(now - Duration::from_millis(1)),
            ..Default::default() }, ag, lg);
        assert_eq!(state.cached().controls.radio_error, issue.radio());
        let new = state.admit_bt_quick(now).unwrap();
        assert!(!state.finish_bt_quick(old, Ok(()), now), "old success cannot clear newer pending");
        assert!(state.cached().controls.pending_radio);
        assert_eq!(state.cached().controls.radio_error, issue.radio());
        assert!(state.finish_bt_quick(new, Ok(()), now));
        assert_eq!(state.cached().controls.radio_error, RadioError::None);
        let failed = state.admit_bt_quick(now).unwrap();
        assert!(state.finish_bt_quick(failed, Err(issue), now));
        drop(state);
        monitor.refresh_now(None); // existing real manual refresh entry, offline monitor starts no worker
        let state = monitor.shared.0.lock().unwrap();
        assert_eq!(state.cached().controls.radio_error, RadioError::None);
        assert!(state.cached().controls.quick_connect_note().is_none());
    }
    let monitor = SystemMonitor::offline_test_monitor();
    let retired = monitor.shared.0.lock().unwrap().admit_bt_quick(Instant::now()).unwrap();
    monitor.invalidate_status();
    let mut state = monitor.shared.0.lock().unwrap();
    assert!(!state.quick_connect_live(retired));
    assert!(state.admit_bt_quick(Instant::now()).is_none(), "revoked worker still owns the single-flight lane");
    assert!(state.finish_bt_quick(retired, Err(BtQuickIssue::Failed), Instant::now()));
    assert_eq!(state.cached().controls.radio_error, RadioError::None, "old lifecycle cannot publish failure");
    assert!(state.admit_bt_quick(Instant::now()).is_some());
}

#[test]
fn w52_handheld_brightness_queued_write_compares_raw_range_and_route() {
    use super::display_ergonomics::{BacklightReadback, handheld_backlight};
    let panel = Backlight { path: "panel".into(), max: ODIN3_MAX_BRIGHTNESS };
    let sample = |key: Backlight, raw| Some(Light { id: key, raw, writable: true });
    let (a, b) = (1000, 1001);
    let mut state = State::default();
    state.publish_light(sample(panel.clone(), a));
    let before = state.cached();
    let old = handheld_backlight(&before, false).unwrap().owned();
    let seen = old.borrowed();
    let route = before.controls.light_route_revision;
    state.publish_light(sample(panel.clone(), a));
    assert_eq!(state.light_observation_revision, seen.revision, "identical probes do not age the intent");
    state.publish_light(sample(panel.clone(), b));
    assert_eq!(state.report.light.as_ref().unwrap().percent(), seen.percent,
        "fixture must exercise equal rounded levels with distinct hardware readings");
    assert_eq!(state.light_route_revision, route, "same screen retains its drag route");
    assert!(!state.admit_light_readback(seen, 70));
    let current = state.cached();
    let current = handheld_backlight(&current, false).unwrap().owned();
    assert!(!state.admit_light_readback(BacklightReadback { revision: current.revision, ..seen }, 70));
    state.publish_light(None);
    assert!(handheld_backlight(&state.cached(), false).is_none());
    state.publish_light(sample(panel.clone(), a));
    assert_ne!(state.light_route_revision, route, "same path and range after observed loss is a new route");
    assert!(!state.admit_light_readback(seen, 70));
    state.publish_light(sample(Backlight { path: panel.path.clone(), max: 2047 }, a));
    assert!(!state.admit_light_readback(seen, 70));
    let snapshot = state.cached();
    let renewed = handheld_backlight(&snapshot, false).unwrap();
    assert!(state.admit_light_readback(renewed, 70));
    assert!(handheld_backlight(&state.cached(), false).is_none(), "pending is not a projected value");
    assert!(!state.admit_light_readback(renewed, 80));
    let job = state.next_fast();
    let (key, _) = job.light.as_ref().unwrap();
    assert_eq!(job.light_seen_raw, Some(a));
    assert!(!sample(key.clone(), b).unwrap().matches_write(key, job.light_seen_raw),
        "the same physical proof is required at worker preflight");
}

#[test]
fn w52_handheld_brightness_coarse_panel_same_physical_position_is_not_reapplied() {
    use super::display_ergonomics::handheld_backlight;
    let key = Backlight { path: "coarse-panel".into(), max: 7 };
    let mut state = State::default();
    state.publish_light(Some(Light { id: key, raw: 4, writable: true }));
    let snapshot = state.cached();
    let seen = handheld_backlight(&snapshot, false).unwrap();
    assert_eq!(seen.percent, 57);
    assert!(!state.admit_light_readback(seen, 55), "55% maps to the already measured raw level 4");
    assert!(state.queued.light.is_none());
    assert!(!state.report.light_error);
    assert!(state.admit_light_readback(seen, 70), "a real new physical level remains actionable");
}

#[test]
fn case_refresh_does_not_transfer_held_steps_to_new_levels() {
    let panel = Backlight { path: "panel".into(), max: 7 };
    let target = Target::Pulse { name: "speaker".into(), index: 1 };
    let sample = |volume, raw| Report {
        audio: Some(Audio {
            current: Output { target: target.clone(), label: String::new() },
            outputs: Vec::new(),
            volume,
            muted: false,
        }),
        light: Some(Light { id: panel.clone(), raw, writable: true }),
        ..Default::default()
    };
    let mut state = State::default();
    state.report = sample(80, 1);
    state.queued.read_audio = true;
    state.queued.read_sysfs = true;
    state.next();
    state.queued.levels(&target, Some(85), false);
    let next = panel.level_target(Some(14), 19, false).unwrap();
    assert_eq!(next, 29);
    state.queued.light = Some((panel.clone(), next));
    state.complete(sample(10, 5));
    let status = state.cached();
    assert!(state.queued.empty());
    assert!(status.controls.audio_error && status.controls.light_error);
    assert_eq!(status.volume_percent, Some(10));
    assert_eq!(status.brightness_percent, Some(71));
}

#[test]
fn s01_05_audio_sink_removal_falls_back_to_speaker_with_volume_ceiling() {
    let output = |name: &str, index| Output {
        target: Target::Pulse { name: name.into(), index }, label: name.into(),
    };
    let speaker = output("alsa_output.internal.speaker", 0);
    let bt = output("bluez_output.AA_BB", 2);
    let dock = output("hdmi-dock", 3);
    let sample = |o: &Output, pct, muted| Audio {
        current: o.clone(), outputs: vec![o.clone()], volume: pct, muted,
    };
    #[derive(Default)]
    struct Mixer { live: Option<Audio>, standby: Option<Audio>, writes: Vec<(Option<u8>, bool)> }
    impl Backend for Mixer {
        fn audio(&mut self) -> Option<Audio> { self.live.clone() }
        fn set_volume(&mut self, target: &Target, level: u8) -> bool {
            let a = self.live.as_mut().filter(|a| &a.current.target == target)
                .or_else(|| self.standby.as_mut().filter(|a| &a.current.target == target)).unwrap();
            a.volume = u16::from(level); self.writes.push((Some(level), a.muted)); true
        }
        fn set_mute(&mut self, target: &Target, mute: bool) -> bool {
            let a = self.live.as_mut().unwrap(); assert_eq!(&a.current.target, target);
            assert!(mute, "speaker protection never unmutes"); a.muted = mute;
            self.writes.push((None, mute)); true
        }
        fn select(&mut self, to: &Target) -> bool {
            let ready = self.standby.take().unwrap();
            assert_eq!(&ready.current.target, to);
            assert!(ready.volume <= 72, "speaker must already be safe before selection");
            self.live = Some(ready); true
        }
        fn light(&mut self) -> Option<Light> { unreachable!() }
        fn set_light(&mut self, _: &Backlight, _: u32) -> bool { unreachable!() }
        fn telemetry(&mut self) -> Health { unreachable!() }
    }
    for (level, muted) in [(145, false), (0, false), (0, true)] {
        let mut external = sample(&bt, 150, false);
        external.outputs.push(speaker.clone());
        let mut mixer = Mixer { live: Some(external), standby: Some(sample(&speaker, level, muted)), ..Default::default() };
        let request = Request::SpeakerFallback { from: bt.target.clone(), to: speaker.target.clone(), ceiling: 72 };
        let (after, ok) = adjust_audio_with_standby(&mut mixer, &request, false, &|| true,
            |m, to| m.standby.as_ref().filter(|a| &a.current.target == to).map(|a| (a.volume, a.muted)));
        assert!(ok);
        let after = after.unwrap();
        assert_eq!((after.volume, after.muted), (level.min(72), muted));
        assert_eq!(mixer.writes.len(), (level > 72) as usize);
    }
    for removed in [&bt, &dock] {
        for muted in [true, false] {
            let mut state = State::default();
            state.audio_prefs_override = Some(AudioUiPrefs { auto_mute_on_unplug: true, max_safe_volume_pct: 72,
                ..Default::default() });
            let available = [speaker.clone()];
            assert_eq!(select_fallback_audio_output(&removed.target, &available), Some(&speaker));
            for a in [sample(removed, 145, false), sample(&speaker, 140, muted)] {
                state.queued.read_audio = true; state.next();
                state.complete(Report { audio: Some(a), ..Default::default() });
            }
            let req = state.queued.audio.take().expect("guarded fallback write");
            let mut mixer = Mixer { live: Some(sample(&speaker, 140, muted)), ..Default::default() };
            let (after, ok) = adjust_audio(&mut mixer, &req, false, &|| true);
            let after = after.unwrap(); assert!(ok); assert_eq!(after.volume, 72);
            assert_eq!(after.muted, muted || removed == &bt);
            if removed == &bt && !muted { assert_eq!(mixer.writes[0], (None, true)); }
            mixer.live = Some(sample(&speaker, 0, true)); mixer.writes.clear();
            let (after, ok) = adjust_audio(&mut mixer, &req, false, &|| true);
            assert!(ok && mixer.writes.is_empty());
            assert!(after.is_some_and(|a| a.volume == 0 && a.muted));
            mixer.live = None;
            assert_eq!(adjust_audio(&mut mixer, &req, false, &|| true), (None, false));
        }
    }
}

#[test]
fn s06_net_diag_invalidates_stale_online_snapshot_on_disconnect_and_recovers() {
    use super::telemetry::Wifi;
    let mut state = State::default();
    state.report.health.wifi = Wifi::Connected;
    let details = |gateway: &str| WifiConnectionDetail { device: "wlan0".into(), ssid: "same".into(),
        gateway: gateway.into(), dns: vec![gateway.into()], ..Default::default() };
    state.report.wifi = Some(WifiSnapshot { detail: Some(details("192.0.2.1")),
        saved: vec![SavedWifiNetwork { name: "same".into(), uuid: "saved-id".into(), active: true }], ..Default::default() });
    for link in [Wifi::Disconnected, Wifi::Connecting, Wifi::Connected] {
        state.queued.read_sysfs = true; state.next_slow();
        state.complete(Report { health: Health { wifi: link, ..Default::default() }, ..Default::default() });
        let snap = state.report.wifi.as_ref().unwrap();
        assert!(snap.detail.is_none() && !snap.saved[0].active);
        assert_eq!(state.queued.read_wifi, link == Wifi::Connected);
        assert!(state.queued.wifi.is_none(), "never issue a scan/connect/disconnect");
    }
    let (refresh, _, _) = state.next_slow();
    assert!(refresh.read_wifi && !refresh.read_sysfs && refresh.wifi.is_none());
    let fresh = details("198.51.100.1");
    // This pre-association observation must not renew the detail throttle,
    // even when delivered under a new attempt. Then model a genuinely
    // current worker with its actual generation and captured sample time.
    let old = Instant::now() - WIFI_DETAIL_RECHECK;
    state.complete(Report { network_generation:refresh.network_generation,
        wifi: Some(WifiSnapshot { detail: Some(fresh.clone()), ..Default::default() }),
        wifi_read_finished: Some(old), ..Default::default() });
    assert!(state.network_details_at.is_none(), "pre-association read must not renew the throttle");
    state.queued.read_wifi = true;
    let (refresh,_,_)=state.next_slow();
    let observed = Instant::now();
    state.complete(Report { network_generation:refresh.network_generation,
        wifi: Some(WifiSnapshot { detail: Some(fresh.clone()), ..Default::default() }),
        wifi_read_finished: Some(observed), ..Default::default() });
    assert_eq!(state.cached().controls.wifi_detail, Some(fresh));
    assert_eq!(state.network_details_at, Some(observed),
        "publishing worker readback cannot extend the throttle timestamp");
    state.queued.read_wifi = true;
    let (refresh,_,_)=state.next_slow();
    state.complete(Report {network_generation:refresh.network_generation,..Report::default()});
    assert!(state.network_details_at.is_none(), "no actual read provides no new observation time");
    let replaced = "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\nGENERAL.CON-PATH:/old\nGENERAL.IP4-CONNECTIVITY:4 (full)\nIP4.DNS[1]:192.0.2.1\nGENERAL.CON-PATH:/new\n";
    assert!(matches!(super::net_diag::parse_nmcli_wifi_readback(replaced),
        super::net_diag::WifiLinkReadback::NoDnsReported(d) if d.dns.is_empty()));
}

#[test]
fn external_audio_unplug_restores_valid_fallback_and_deduplicates_outputs() {
    let internal = Output {
        target: Target::Pulse { name: "alsa_output.internal.analog-stereo".into(), index: 1 },
        label: "Built-in Speakers".into(),
    };
    let hdmi = Output {
        target: Target::Pulse { name: "alsa_output.hdmi-stereo".into(), index: 2 },
        label: "HDMI Monitor Audio".into(),
    };
    let usb_dac = Output {
        target: Target::Pulse { name: "alsa_output.usb-dock".into(), index: 3 },
        label: "USB-C Dock Audio".into(),
    };

    // Unplugging HDMI prefers surviving internal speakers over other external sinks.
    let surviving = [usb_dac.clone(), internal.clone()];
    assert_eq!(select_fallback_audio_output(&hdmi.target, &surviving), Some(&internal));
    // If only another external output remains, fall back to it cleanly.
    assert_eq!(select_fallback_audio_output(&hdmi.target, &[usb_dac.clone()]), Some(&usb_dac));
    // Empty or unplugged-only lists never panic.
    assert_eq!(select_fallback_audio_output(&hdmi.target, &[]), None);
    assert_eq!(select_fallback_audio_output(&hdmi.target, &[hdmi.clone()]), None);

    // Mismatched mid-hotplug readback (vanished HDMI as current, only speakers in outputs)
    // revokes queued HDMI steps, marks error, and arms one bounded fast recovery read.
    let mut state = State::default();
    state.report.audio = Some(Audio {
        current: hdmi.clone(),
        outputs: vec![internal.clone(), hdmi.clone()],
        volume: 60,
        muted: false,
    });
    state.queued.read_audio = true;
    state.next();
    state.queued.levels(&hdmi.target, Some(75), false);
    state.complete(Report {
        audio: Some(Audio {
            current: hdmi.clone(),
            outputs: vec![internal.clone()],
            volume: 60,
            muted: false,
        }),
        ..Default::default()
    });
    assert!(state.report.audio.is_none());
    assert!(state.queued.audio.is_none());
    assert!(state.report.audio_error);
    assert!(state.audio_retry.is_some());

    // Recovery read restores built-in speakers and deduplicates aliased targets.
    state.queued.read_audio = true;
    state.next();
    state.complete(Report {
        audio: Some(Audio {
            current: internal.clone(),
            outputs: vec![internal.clone(), internal.clone()],
            volume: 35,
            muted: false,
        }),
        ..Default::default()
    });
    let status = state.cached();
    assert!(!status.controls.audio_error);
    assert_eq!(status.controls.current, Some(internal.clone()));
    assert_eq!(status.controls.outputs, vec![internal.clone()]);
    assert_eq!(status.volume_percent, Some(35));
    assert!(state.audio_retry.is_none());

    // Transient empty output list during dock unplug arms exactly one recovery read (no loop).
    state.queued.read_audio = true;
    state.next();
    state.complete(Report {
        audio: Some(Audio {
            current: internal.clone(),
            outputs: Vec::new(),
            volume: 35,
            muted: false,
        }),
        ..Default::default()
    });
    assert!(state.audio_retry.is_some());
    state.queued.read_audio = true;
    state.next();
    state.complete(Report {
        audio: Some(Audio {
            current: internal,
            outputs: Vec::new(),
            volume: 35,
            muted: false,
        }),
        ..Default::default()
    });
    assert!(state.audio_retry.is_none());
}

#[test]
fn external_display_unplug_restores_valid_output_without_mutating_auto_hdr_or_dock_config() {
    let user_config = DockGraphicsConfig {
        auto_hdr: true,
        hdr_output_enabled: true,
        dock_resolution: Some((3840, 2160)),
        dock_refresh_mhz: Some(60_000),
    };
    let expected_config = user_config.clone();

    let internal = DisplayOutput { name: "DSI-1".into(), connected: true, internal: true };
    let hdmi_connected = DisplayOutput { name: "HDMI-A-1".into(), connected: true, internal: false };
    let hdmi_unplugged = DisplayOutput { name: "HDMI-A-1".into(), connected: false, internal: false };
    let dp_connected = DisplayOutput { name: "DP-1".into(), connected: true, internal: false };
    let blank_name = DisplayOutput { name: "   ".into(), connected: true, internal: true };

    // While docked and connected, external display stays selected.
    let docked = [internal.clone(), hdmi_connected];
    assert_eq!(
        resolve_display_hotplug(Some("HDMI-A-1"), &docked, &user_config),
        Some(&docked[1])
    );

    // Unplugging HDMI restores the internal panel without altering user Auto-HDR / dock configs.
    let undocked = [blank_name.clone(), hdmi_unplugged.clone(), dp_connected.clone(), internal.clone()];
    assert_eq!(
        resolve_display_hotplug(Some("HDMI-A-1"), &undocked, &user_config),
        Some(&internal)
    );
    // If internal panel is absent, falls back to another valid connected output.
    let external_only = [blank_name, hdmi_unplugged.clone(), dp_connected.clone()];
    assert_eq!(
        resolve_display_hotplug(Some("HDMI-A-1"), &external_only, &user_config),
        Some(&dp_connected)
    );
    // Empty or all-disconnected output lists return None without crashing.
    assert_eq!(resolve_display_hotplug(Some("HDMI-A-1"), &[], &user_config), None);
    assert_eq!(resolve_display_hotplug(Some("HDMI-A-1"), &[hdmi_unplugged], &user_config), None);
    // User Auto-HDR and dock graphics configs remain strictly preserved.
    assert_eq!(user_config, expected_config);
}

#[test]
fn backlight_hotplug_drop_and_zero_max_panel_never_panic_or_write_invalid_raw() {
    let broken = Backlight { path: "broken".into(), max: 0 };
    assert_eq!(broken.raw_target(50), 0);
    assert_eq!(broken.quantized_percent(50), 50);

    let panel = Backlight { path: "panel".into(), max: 100 };
    let mut state = State::default();
    state.report.light = Some(Light { id: panel.clone(), raw: 50, writable: true });
    state.queued.read_sysfs = true;
    state.next();
    state.queued.light = Some((panel.clone(), 60));

    // Malformed zero-max reading during display hotplug is rejected, revokes stale write,
    // and arms a single bounded recovery read without looping on repeated absence.
    state.complete(Report {
        light: Some(Light { id: broken, raw: 0, writable: true }),
        ..Default::default()
    });
    assert!(state.report.light.is_none());
    assert!(state.queued.light.is_none());
    assert!(state.report.light_error);
    assert!(state.light_retry.is_some());

    state.queued.read_sysfs = true;
    state.next();
    state.complete(Report { light: None, ..Default::default() });
    assert!(state.light_retry.is_none());

    // Valid panel restoration restores writable brightness, but does not certify the revoked step.
    state.queued.read_sysfs = true;
    state.next();
    state.complete(Report {
        light: Some(Light { id: panel, raw: 50, writable: true }),
        ..Default::default()
    });
    let status = state.cached();
    assert!(status.controls.light_error);
    assert!(status.can_set_brightness);
    assert_eq!(status.brightness_percent, Some(50));
}

#[test]
fn s01_brightness_min_floor_and_clamping_never_black_out_screen() {
    for max in [1_u32, 7, 20, 100, 4095] {
        let panel = Backlight { path: "panel0".into(), max };
        // Every requested value down to 0% maps to raw >= 1 so the display never blacks out.
        for req in [0_u8, 1, 4, 5] {
            let raw = panel.raw_target(req);
            assert!((1..=max).contains(&raw), "max={max} req={req} raw={raw}");
            if max <= 100 || req >= 5 {
                assert!(panel.quantized_percent(req) >= 5, "max={max} req={req}");
            }
        }
        assert_eq!(panel.raw_target(100), max);
        assert_eq!(panel.raw_target(255), max);
        assert_eq!(panel.quantized_percent(255), 100);
    }

    // Zero-max broken panel never returns a writable target, even for absolute clicks.
    let broken = Backlight { path: "broken".into(), max: 0 };
    assert_eq!(broken.level_target(Some(50), 80, true), None);
    assert_eq!(broken.level_target(Some(50), 80, false), None);

    // Fine panel clamps requested values to 5..=100 for both relative and absolute input.
    let fine = Backlight { path: "fine".into(), max: 1000 };
    assert_eq!(fine.level_target(Some(50), 0, true), Some(5));
    assert_eq!(fine.level_target(Some(50), 2, false), Some(5));
    assert_eq!(fine.level_target(Some(50), 250, true), Some(100));

    // Coarse panel (7 steps) never steps down below raw=1 (14%).
    let coarse = Backlight { path: "coarse".into(), max: 7 };
    assert_eq!(coarse.level_target(Some(14), 5, false), None);
    assert_eq!(coarse.level_target(Some(14), 0, false), None);
}

#[test]
fn s01_missing_sink_and_backlight_graceful_fallback_without_stuck_ui_state() {
    let mut state = State::default();
    state.queued.read_audio = true;
    state.queued.read_sysfs = true;
    state.next();
    state.complete(Report {
        audio: None,
        light: None,
        ..Default::default()
    });
    let status = state.cached();
    assert!(!status.controls.loading);
    assert!(!status.controls.pending_audio);
    assert!(!status.controls.pending_light);
    assert!(!status.controls.switching);
    assert!(!status.can_set_volume);
    assert_eq!(status.volume_percent, None);
    assert_eq!(status.controls.current, None);
    assert!(status.controls.outputs.is_empty());
    assert!(!status.can_set_brightness);
    assert_eq!(status.brightness_percent, None);
    assert_eq!(status.controls.light, None);
}

#[test]
fn s03_controls_invalidate_status_resets_cached_and_pending_state_on_wake() {
    let monitor = SystemMonitor::default();
    let target = Target::Pulse { name: "speakers".into(), index: 1 };
    let panel = Backlight { path: "panel".into(), max: 100 };
    {
        let mut s = monitor.shared.0.lock().unwrap();
        s.report.audio = Some(Audio {
            current: Output { target: target.clone(), label: "Speakers".into() },
            outputs: vec![Output { target: target.clone(), label: "Speakers".into() }],
            volume: 65,
            muted: false,
        });
        s.report.light = Some(Light { id: panel.clone(), raw: 70, writable: true });
        s.queued.levels(&target, Some(80), false);
        s.queued.light = Some((panel, 90));
        s.audio_at = Some(Instant::now());
        s.audio_retry = Some(Instant::now());
        s.light_retry = Some(Instant::now());
    }

    monitor.invalidate_status();

    let s = monitor.shared.0.lock().unwrap();
    assert!(s.queued.empty());
    assert!(s.active.empty());
    assert!(s.report.audio.is_none());
    assert!(s.report.light.is_none());
    assert!(s.audio_at.is_none());
    assert!(s.audio_retry.is_none());
    assert!(s.light_retry.is_none());
    assert!(s.wake.is_empty());
}

#[cfg(test)]
mod drawer_level_tests {
    use super::*;
    use std::sync::{atomic::AtomicU8, mpsc};

    struct Fixture {
        level: Arc<AtomicU8>,
        gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    }
    impl Backend for Fixture {
        fn audio(&mut self) -> Option<Audio> {
            let value = self.level.load(Ordering::SeqCst);
            let current = Output { target: Target::Pulse { name: "fixture".into(), index: 1 }, label: "Fixture".into() };
            Some(Audio { current: current.clone(), outputs: vec![current], volume: value.into(), muted: value == 73 })
        }
        fn light(&mut self) -> Option<Light> {
            Some(Light { id: Backlight { path: "panel".into(), max: 100 },
                raw: self.level.load(Ordering::SeqCst).into(), writable: true })
        }
        fn telemetry(&mut self) -> Health {
            let (entered, release) = self.gate.take().expect("fast level job must not run telemetry");
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(5)).expect("test failed to release slow telemetry");
            Health::default()
        }
        fn set_volume(&mut self, _: &Target, _: u8) -> bool { panic!("fixture must not write") }
        fn set_mute(&mut self, _: &Target, _: bool) -> bool { panic!("fixture must not write") }
        fn select(&mut self, _: &Target) -> bool { panic!("fixture must not write") }
        fn set_light(&mut self, _: &Backlight, _: u32) -> bool { panic!("fixture must not write") }
        fn radios(&mut self) -> Radios { panic!("must not poll radios") }
        fn mixer_snapshot(&mut self) -> MixerSnapshot { panic!("must not scan mixer") }
    }

    #[test]
    fn w50_power_live_dedicated_scheduler_keeps_light_without_combined_telemetry() {
        let mut backend = Fixture { level: Arc::new(AtomicU8::new(42)), gate: None };
        // The established fixture panics if the slow combined collector is
        // called. Independent health must still preserve the original light.
        let job = Job { read_sysfs: true, independent_health: true, ..Default::default() };
        let report = execute(&mut backend, &job, || true);
        assert_eq!(report.light.unwrap().raw, 42);
        assert!(report.health_sampled_at.is_none());
    }

    #[test]
    fn w36b_passive_clock_wakes_only_on_changed_text() {
        let mut s = State::default();
        let ctx = egui::Context::default();
        let job = Job { read_clock: true, ..Default::default() };
        s.report.clock = Some((7, "12:30".into()));
        s.report.clock_window = Some((420, 480));
        s.report.clock_read_at = Some(Instant::now());
        s.report.clock_wake = Some(crate::odin_resume::recovery::global_wake_epoch());
        for (previous, stamp, text, expected) in [(7, 7, "12:30", false), (7, 7, "12:31", true), (6, 7, "12:31", true)] {
            s.report.clock.as_mut().unwrap().0 = previous;
            s.wake.push(ctx.clone());
            assert!(job.passive_read());
            let before = Some((s.visible_snapshot(Some(420)), Some(420)));
            s.report.clock = Some((stamp, text.into()));
            assert_eq!(!s.completion_wakes(before).is_empty(), expected);
            assert!(s.wake.is_empty());
        }
        s.wake.push(ctx);
        assert_eq!(s.completion_wakes(None).len(), 1); // interaction, not a read
    }

    #[test]
    fn w52_visible_clock_requires_fresh_same_wake_civil_window() {
        let t = Instant::now();
        let mut s = State::default();
        let epoch = crate::odin_resume::recovery::global_wake_epoch();
        s.report.clock = Some((7, "12:31".into()));
        s.report.clock_window = Some((450, 510));
        s.report.clock_read_at = Some(t);
        s.report.clock_wake = Some(epoch.wrapping_sub(1));
        assert_eq!(s.visible_clock(Some(451), t), None);
        s.report.clock_wake = Some(epoch);
        assert_eq!(s.visible_clock(Some(449), t), None);
        assert_eq!(s.visible_clock(Some(451), t), Some(("12:31", 510)));
        assert_eq!(s.visible_clock(Some(480), t), None); // UTC minute changed
        assert_eq!(s.visible_clock(Some(451), t + clock::MAX_AGE), None);
    }

    #[test]
    fn blocked_slow_worker_does_not_delay_two_drawer_opens_or_repaint() {
        let mut monitor = SystemMonitor::default();
        monitor.started = true; // only the two fixture workers below may run
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let (repaint_tx, repaints) = mpsc::channel();
        ctx.set_request_repaint_callback(move |info| {
            if info.viewport_id == egui::ViewportId::ROOT { let _ = repaint_tx.send(()); }
        });
        let (entered, blocked) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let slow_level = Arc::new(AtomicU8::new(20));
        let fast_level = Arc::new(AtomicU8::new(73));
        {
            let mut s = monitor.shared.0.lock().unwrap();
            s.queued.read_sysfs = true;
            s.queued.read_audio = true;
        }
        let shared = monitor.shared.clone();
        let slow = std::thread::spawn(move || run_slow(shared, Fixture { level: slow_level, gate: Some((entered, gate)) }, |b, j, running| execute(b, j, running)));
        blocked.recv_timeout(Duration::from_secs(2)).expect("slow fixture entered telemetry");
        let shared = monitor.shared.clone();
        let level = fast_level.clone();
        let fast = std::thread::spawn(move || run_fast(shared, Fixture { level, gate: None }, |b, j, running| {
            assert!(j.read_levels && !j.read_sysfs && !j.read_audio && !j.read_radios && !j.read_mixer);
            execute(b, j, running)
        }));
        let mut previous_audio_at = None;
        for (visit, value) in [73u8, 36].into_iter().enumerate() {
            fast_level.store(value, Ordering::SeqCst);
            // Consume egui's startup/previous-frame repaints; only a new worker wake counts.
            for _ in 0..3 {
                let mut out = ctx.run_ui(Default::default(), |_| {});
                textures.finish(&mut out);
            }
            while repaints.try_recv().is_ok() {}
            let start = Instant::now();
            monitor.prime_drawer_levels(&ctx);
            repaints.recv_timeout(Duration::from_secs(2)).expect("readback woke this drawer before slow telemetry finished");
            let s = monitor.shared.0.lock().unwrap();
            let status = s.cached();
            assert!(s.active.read_sysfs && s.wake.contains(&ctx));
            assert_eq!(status.controls.light_raw, Some(value.into()));
            assert_eq!(status.volume_percent, Some(value));
            assert_eq!(status.volume_muted, value == 73);
            assert!(s.audio_at > previous_audio_at);
            previous_audio_at = s.audio_at;
            assert_eq!((s.audio_gen, s.light_gen), (visit as u64 + 1, visit as u64 + 1));
            eprintln!("synthetic drawer visit {visit}: {:?}", start.elapsed());
        }
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        while !monitor.shared.0.lock().unwrap().active.empty() {
            assert!(Instant::now() < until, "slow fixture did not finish");
            std::thread::yield_now();
        }
        {
            let s = monitor.shared.0.lock().unwrap();
            assert_eq!(s.cached().volume_percent, Some(36)); // stale 20 is rejected
            assert_eq!(s.cached().controls.light_raw, Some(36));
        }
        drop(monitor);
        fast.join().unwrap();
        slow.join().unwrap();
    }

    #[test]
    fn fast_command_filter_never_forwards_inventory_or_mutations() {
        use host::Executor;
        #[derive(Default)]
        struct Recorder(usize);
        impl Executor for Recorder {
            fn command(&mut self, _: &str, _: &[&str]) -> Option<String> { self.0 += 1; Some("fixture".into()) }
        }
        let mut recorder = Recorder::default();
        let mut levels = LevelExec(&mut recorder);
        for (tool, args) in [("wpctl", &["status", "-n"][..]), ("pactl", &["list", "cards"]),
            ("nmcli", &["radio"]), ("bluetoothctl", &["show"]), ("pactl", &["set-sink-mute", "1", "1"])] {
            assert!(levels.command(tool, args).is_none());
        }
        assert!(levels.command("wpctl", &["get-volume", "1"]).is_some());
        assert_eq!(recorder.0, 1);
        assert_eq!(DRAWER_LEVEL_BUDGET.as_millis(), 50);
    }
}

#[test]
fn fast_write_lane_bypasses_slow_telemetry_and_blocks_stale_readback() {
    let target = Target::Pulse { name: "speakers".into(), index: 1 };
    let panel = Backlight { path: "panel".into(), max: 100 };
    let mut state = State::default();
    state.report.audio = Some(Audio {
        current: Output { target: target.clone(), label: "Speakers".into() },
        outputs: vec![Output { target: target.clone(), label: "Speakers".into() }],
        volume: 50,
        muted: false,
    });
    state.report.light = Some(Light { id: panel.clone(), raw: 40, writable: true });

    // Queue a slow telemetry/audio/radio refresh and start it on the slow lane.
    state.queued.read_sysfs = true;
    state.queued.read_audio = true;
    state.queued.read_radios = true;
    assert!(state.has_slow_work() && !state.has_fast_work());
    let (slow_job, slow_audio_gen, slow_light_gen) = state.next_slow();
    assert!(slow_job.read_sysfs && slow_job.read_audio && slow_job.read_radios);

    // While the slow poll is in flight, interactive slider drags arrive on the fast lane.
    state.queued.levels(&target, Some(75), false);
    state.queued.light = Some((panel.clone(), 80));
    assert!(state.has_fast_work());
    let fast_job = state.next_fast();
    assert!(fast_job.audio.is_some() && fast_job.light.is_some());
    assert!(!fast_job.read_sysfs && !fast_job.read_radios);

    // Fast lane completes first with the user's new volume (75%) and brightness (80%).
    state.complete_fast(Report {
        audio: Some(Audio {
            current: Output { target: target.clone(), label: "Speakers".into() },
            outputs: vec![Output { target: target.clone(), label: "Speakers".into() }],
            volume: 75,
            muted: false,
        }),
        light: Some(Light { id: panel.clone(), raw: 80, writable: true }),
        ..Default::default()
    });
    assert_eq!(state.cached().volume_percent, Some(75));
    assert_eq!(state.cached().brightness_percent, Some(80));

    // Slow telemetry finishes later with stale pre-drag volume (50%) and brightness (40%).
    // Health updates, but stale audio/light must NOT overwrite the newer fast-lane writes.
    state.complete_slow(
        Report {
            audio: Some(Audio {
                current: Output { target: target.clone(), label: "Speakers".into() },
                outputs: vec![Output { target, label: "Speakers".into() }],
                volume: 50,
                muted: false,
            }),
            light: Some(Light { id: panel, raw: 40, writable: true }),
            health: Health { wifi: super::telemetry::Wifi::Connected, ..Default::default() },
            ..Default::default()
        },
        slow_audio_gen,
        slow_light_gen,
    );
    let cached = state.cached();
    assert_eq!(cached.volume_percent, Some(75));
    assert_eq!(cached.brightness_percent, Some(80));
    assert_eq!(cached.health.wifi, super::telemetry::Wifi::Connected);
    assert!(!cached.controls.audio_error);
    assert!(!cached.controls.light_error);
}

#[test]
fn odin3_perceptual_backlight_curve_is_monotonic_and_sublinear() {
    let panel = Backlight { path: "ae94000.dsi.0".into(), max: ODIN3_MAX_BRIGHTNESS };
    let curve = BacklightCurve::odin3();

    // 0% maps to the safe anti-blackout floor (never 0 / black screen).
    let raw_0 = panel.raw_target(0);
    assert_eq!(raw_0, curve.min_visible());
    assert!(raw_0 >= 1);

    // 50% perceptual is strictly less than linear 50% (2048).
    let raw_50 = panel.raw_target(50);
    assert!(raw_50 < ODIN3_MAX_BRIGHTNESS / 2, "expected perceptual 50% ({raw_50}) < linear 50%");

    // 100% maps to full panel max_brightness.
    assert_eq!(panel.raw_target(100), ODIN3_MAX_BRIGHTNESS);

    // Monotonic across 0..=100 and inverse Light::percent() round-trips cleanly.
    let mut prev = 0_u32;
    for pct in 0_u8..=100 {
        let raw = panel.raw_target(pct);
        assert!(raw >= prev, "non-monotonic at {pct}%: {raw} < {prev}");
        prev = raw;
        let light = Light { id: panel.clone(), raw, writable: true };
        // Anti-blackout floor (raw >= 1) never reports a false 0%.
        assert_eq!(light.percent(), pct.max(1));
    }
}

#[test]
fn w53_mono_inlet_never_arms_speaker_hotplug_write() {
    // Use the real Pulse Host parser and normal worker/reducer boundary, never
    // device I/O. The native virtual inlet deliberately has no active port.
    struct Pulse {
        rows: Vec<(&'static str, &'static str, u32)>,
        current: &'static str,
        writes: Vec<Vec<String>>,
    }
    impl host::Executor for Pulse {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            match (tool, args) {
                ("pactl", ["get-default-sink"]) => Some(self.current.into()),
                ("pactl", ["--format=json", "list", "sinks"]) => {
                    let rows: Vec<_> = self.rows.iter().map(|(name, label, index)| serde_json::json!({
                        "name": name, "description": label, "index": index, "mute": false,
                        "volume": {"front-left": {"value_percent":"140%", "value":91750}},
                    })).collect();
                    Some(serde_json::to_string(&rows).unwrap())
                }
                ("pactl", ["set-sink-volume" | "set-sink-mute" | "set-default-sink", ..])
                | ("wpctl", ["set-volume" | "set-mute" | "set-default", ..]) => {
                    self.writes.push(args.iter().map(|s| s.to_string()).collect());
                    None
                }
                _ => None,
            }
        }
    }
    const USB: (&str, &str, u32) = ("alsa_output.usb.synthetic", "USB A", 1);
    const BT_A: (&str, &str, u32) = ("bluez_output.synthetic_a", "Bluetooth A", 2);
    const BT_B: (&str, &str, u32) = ("bluez_output.synthetic_b", "Bluetooth B", 3);
    const SPEAKER: (&str, &str, u32) = ("alsa_output.internal.speaker", "Built-in Speakers", 4);
    const INLET: (&str, &str, u32) = ("aurora.accessibility.mono.21-9.in", "Aurora Mono Audio", 5);
    fn refresh(state: &mut State, host: &mut host::Host<Pulse>, rows: &[(&'static str, &'static str, u32)], current: &'static str) {
        host.exec.rows = rows.to_vec();
        host.exec.current = current;
        state.queued.read_audio = true;
        let job = state.next();
        let report = execute(host, &job, || true);
        if current == INLET.0 {
            assert!(report.audio.is_none(), "a virtual default is not a physical route");
        } else {
            assert!(report.audio.is_some(), "a genuine complete graph must reach State");
        }
        state.complete(report);
    }
    for personal in [USB, BT_A] {
        for auto in [false, true] {
            for next in [SPEAKER, BT_B] {
                let mut state = State::default();
                state.audio_prefs_override = Some(AudioUiPrefs {
                    auto_mute_on_unplug: auto, max_safe_volume_pct: 75, ..Default::default()
                });
                let mut host = host::Host { exec: Pulse { rows: vec![], current: personal.0, writes: vec![] } };
                refresh(&mut state, &mut host, &[personal, SPEAKER], personal.0);
                for _ in 0..2 {
                    refresh(&mut state, &mut host, &[personal, SPEAKER, INLET], INLET.0);
                    assert!(state.queued.audio.is_none());
                    assert!(!state.unplug_guard.speaker_needs_cap);
                    assert!(state.report.audio.is_none());
                    assert!(!state.cached().can_set_volume);
                    // A stale caller can still hold the pre-filter graph. Check
                    // write admission independently of the host readback.
                    let output = |(name, label, index): (&str, &str, u32)| Output {
                        target: Target::Pulse { name: name.to_owned(), index }, label: label.to_owned(),
                    };
                    let inlet = output(INLET);
                    let from = output(personal);
                    let stale = Audio {
                        current: inlet.clone(), outputs: vec![from.clone(), inlet.clone()],
                        volume: 140, muted: false,
                    };
                    assert!(mono_inlet_target(&stale.current.target));
                    assert!(reconcile_audio_snapshot(Some(stale.clone())).is_none());
                    assert!(select_fallback_audio_output(&from.target, std::slice::from_ref(&inlet)).is_none());
                    assert!(!(Request::LimitSpeaker { target: inlet.target.clone(), ceiling: 75, mute: true })
                        .valid_for(&stale, false));
                    let physical = Audio { current: from.clone(), ..stale };
                    assert!(!(Request::Switch { from: from.target.clone(), to: inlet.target.clone() })
                        .valid_for(&physical, false));
                    assert!(!(Request::SpeakerFallback { from: from.target.clone(), to: inlet.target, ceiling: 75 })
                        .valid_for(&physical, false));
                    assert_eq!(reconcile_audio_snapshot(Some(physical)).unwrap().outputs, vec![from]);
                    assert!(host.exec.writes.is_empty());
                }
                if next == SPEAKER {
                    refresh(&mut state, &mut host, &[SPEAKER], next.0);
                } else {
                    refresh(&mut state, &mut host, &[next, SPEAKER], next.0);
                }
                if next == SPEAKER {
                    // Only the real replacement is protected, irrespective of
                    // whether the separate auto-mute preference is on.
                    assert!(matches!(&state.queued.audio,
                        Some(Request::LimitSpeaker { target: Target::Pulse { name, .. }, ceiling: 75, mute })
                            if name == SPEAKER.0 && *mute == auto));
                    let old = state.next_fast();
                    assert!(old.hotplug_live());
                    // Observe another intermediate graph before the old
                    // fast fallback worker acts, then even the same numeric
                    // physical speaker cannot revive the revoked old write.
                    host.exec.rows = vec![personal, SPEAKER, INLET];
                    host.exec.current = INLET.0;
                    state.queued.read_audio = true;
                    let (slow, ag, lg) = state.next_slow();
                    let report = execute(&mut host, &slow, || true);
                    state.complete_slow(report, ag, lg);
                    assert!(!old.hotplug_live());
                    host.exec.current = SPEAKER.0;
                    let late = execute(&mut host, &old, || true);
                    assert!(late.audio_error);
                    assert!(host.exec.writes.is_empty());
                    state.complete_fast(late);
                    assert!(state.report.audio.is_none(), "a retired late read must not republish a stale route");
                } else {
                    assert!(state.queued.audio.is_none(), "another real personal output is not speakers");
                }
                refresh(&mut state, &mut host, &[personal, SPEAKER], personal.0);
                assert!(state.queued.audio.is_none());
                assert!(host.exec.writes.is_empty(), "no gain, mute or reselect during virtual transitions");
            }
        }
    }
}

#[test]
fn headphone_unplug_passive_refresh_queues_speaker_auto_mute() {
    let headphones = Output {
        target: Target::Pulse { name: "alsa_output.headphones".into(), index: 1 },
        label: "Wired Headphones".into(),
    };
    let speakers = Output {
        target: Target::Pulse { name: "alsa_output.internal.analog-stereo".into(), index: 2 },
        label: "Built-in Speakers".into(),
    };

    let mut state = State::default();
    state.queued.read_audio = true;
    state.next();
    state.complete(Report {
        audio: Some(Audio {
            current: headphones.clone(),
            outputs: vec![headphones, speakers.clone()],
            volume: 65,
            muted: false,
        }),
        ..Default::default()
    });
    assert!(state.queued.audio.is_none());

    // Passive refresh sees headphones unplugged and speakers active & unmuted -> auto-mute queued.
    state.queued.read_audio = true;
    state.next();
    state.complete(Report {
        audio: Some(Audio {
            current: speakers.clone(),
            outputs: vec![speakers.clone()],
            volume: 65,
            muted: false,
        }),
        ..Default::default()
    });
    assert!(matches!(
        state.queued.audio,
        Some(Request::Levels { ref target, volume: None, mute: true }) if *target == speakers.target
    ));
}

#[test]
fn audio_ui_prefs_disables_unplug_mute_and_clamps_max_safe_volume() {
    let headphones = Output {
        target: Target::Pulse { name: "alsa_output.headphones".into(), index: 1 },
        label: "Wired Headphones".into(),
    };
    let speakers = Output {
        target: Target::Pulse { name: "alsa_output.internal.analog-stereo".into(), index: 2 },
        label: "Built-in Speakers".into(),
    };

    let mut state = State::default();
    state.audio_prefs_override = Some(AudioUiPrefs {
        ui_sounds_enabled: true,
        auto_mute_on_unplug: false,
        max_safe_volume_pct: 75,
    });
    state.queued.read_audio = true;
    state.next();
    state.complete(Report {
        audio: Some(Audio {
            current: headphones.clone(),
            outputs: vec![headphones, speakers.clone()],
            volume: 65,
            muted: false,
        }),
        ..Default::default()
    });
    state.queued.read_audio = true;
    state.next();
    state.complete(Report {
        audio: Some(Audio {
            current: speakers.clone(),
            outputs: vec![speakers.clone()],
            volume: 65,
            muted: false,
        }),
        ..Default::default()
    });
    // auto_mute_on_unplug == false -> must NOT queue speaker mute.
    assert!(state.queued.audio.is_none());

    // Volume clamp honors max_safe_volume_pct == 75%.
    let ceil = state.live_audio_prefs().max_safe_volume_pct;
    assert_eq!(audio_mixer::clamp_volume_to_ceiling(95, ceil), 75);
}

#[test]
fn hci_quick_connect_cmd_enforces_hci_only_adapter_and_valid_mac() {
    let ok = build_hci_quick_connect_cmd("hci0", "aa:bb:cc:dd:ee:ff").expect("hci0 + valid MAC must succeed");
    assert_eq!(ok.program, "bluetoothctl");
    assert_eq!(ok.args, vec!["connect", "AA:BB:CC:DD:EE:FF"]);

    // Wi-Fi / non-hci adapters and invalid MACs are strictly rejected.
    assert!(build_hci_quick_connect_cmd("phy0", "AA:BB:CC:DD:EE:FF").is_err());
    assert!(build_hci_quick_connect_cmd("all", "AA:BB:CC:DD:EE:FF").is_err());
    assert!(build_hci_quick_connect_cmd("", "AA:BB:CC:DD:EE:FF").is_err());
    assert!(build_hci_quick_connect_cmd("hci0", "not-a-mac").is_err());
    assert!(build_hci_quick_connect_cmd("hci0", "AA:BB:CC:DD:EE:FF; rm -rf /").is_err());
}

#[test]
fn qam_missing_light_reads_immediately_without_polling_on_each_repaint() {
    let now = Instant::now();
    let mut state = State::default();
    state.refresh.finish(now, false);
    state.queue_sysfs_snapshot(false, now);
    assert!(!state.queued.read_sysfs);
    state.active.read_sysfs = true;
    state.queue_sysfs_snapshot(true, now);
    assert!(!state.queued.read_sysfs);
    state.active.read_sysfs = false;
    state.queue_sysfs_snapshot(true, now);
    assert!(state.queued.read_sysfs);
    state.queued.read_sysfs = false;
    state.queue_sysfs_snapshot(true, now + Duration::from_millis(16));
    assert!(!state.queued.read_sysfs);
    state.queue_sysfs_snapshot(true, now + Duration::from_secs(4));
    assert!(state.queued.read_sysfs);
}

#[test]
fn w14_combo_uses_reachable_raw_step_without_reinterpreting_absolute_touch() {
    let light = |max| Backlight { path: PathBuf::from("fixture-backlight"), max };
    let low = light(7);
    let shown = super::scale_brightness_percent(4, 7);
    assert_eq!(low.raw_target(low.step_level_target(Some(shown), -1).unwrap()), 3);
    assert_eq!(low.raw_target(low.step_level_target(Some(shown), 1).unwrap()), 5);
    for max in [10, 20, 64, 4085] {
        let light = light(max);
        let shown = light.quantized_percent(50);
        let up = light.step_level_target(Some(shown), 1).unwrap();
        let down = light.step_level_target(Some(shown), -1).unwrap();
        assert!(light.raw_target(up) > light.raw_target(shown));
        assert!(light.raw_target(down) < light.raw_target(shown));
        assert_eq!(light.level_target(Some(shown), 32, true), Some(32));
        assert_eq!(light.step_level_target(None, 1), None);
        assert_eq!(light.step_level_target(Some(100), 1), None);
    }
    assert_eq!(light(0).step_level_target(Some(50), 1), None);
}


#[cfg(test)]
mod w52_mixer_sampling_tests {
    use super::*;

    // Two exact inventories before and two after the write, then an independent
    // publication that confirms positive ownership against its second list.
    const CONFIRMATION_FIRST_LIST: usize = 5;
    const CONFIRMATION_LAST_LIST: usize = CONFIRMATION_FIRST_LIST + 1;

    #[derive(Default)]
    struct Pulse {
        lists: usize,
        writes: usize,
        birth_probes: [usize; CONFIRMATION_LAST_LIST],
        recycle: bool,
        muted: bool,
        raised: bool,
    }

    impl host::Executor for Pulse {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            match (tool, args) {
                ("pactl", ["info"]) => Some("Cookie: 1234:4567\n".into()),
                ("pactl", ["list", "sinks"]) => Some("Sink #9\n\tobject.serial = \"500\"\n".into()),
                ("pactl", ["list", "sink-inputs"]) => {
                    self.lists += 1;
                    let mut raw = String::new();
                    // Put sixteen unrelated rows ahead of the selected one in
                    // both publication lists, beyond the ordinary probe budget.
                    if matches!(self.lists, CONFIRMATION_FIRST_LIST | CONFIRMATION_LAST_LIST) {
                        for id in 100..116 {
                            raw.push_str(&format!("Sink Input #{id}\nSink: 9\nMute: no\nProperties:\n\tapplication.name = \"Other\"\n\tapplication.process.id = \"{id}\"\n\tobject.serial = \"{id}\"\n"));
                        }
                    }
                    // A positive identity does not authorize publishing levels
                    // from the first list. Give the second list the fresh values.
                    let publish_fresh = self.lists != CONFIRMATION_FIRST_LIST;
                    let mute = if self.muted && publish_fresh { "yes" } else { "no" };
                    let gain = if self.raised && publish_fresh { "32768 / 50%" } else { "16384 / 25%" };
                    raw.push_str(&format!("Sink Input #41\nSink: 9\nMute: {mute}\nVolume: mono: {gain} / -1 dB\nProperties:\n\tapplication.name = \"Mixer\"\n\tapplication.process.id = \"19\"\n\tpipewire.sec.pid = \"19\"\n\tobject.serial = \"74\"\n"));
                    Some(raw)
                }
                ("/usr/bin/cat", [path]) if path.starts_with("/proc/") && path.ends_with("/stat") => {
                    let inventory = self.lists.checked_sub(1).expect("birth probe needs an inventory");
                    self.birth_probes[inventory] += 1;
                    let ticks = if self.recycle && self.lists == CONFIRMATION_FIRST_LIST { 901 } else { 732 };
                    (*path == "/proc/19/stat").then(|| format!("19 (synthetic) S {}{ticks}\n", "0 ".repeat(18)))
                }
                ("pactl", ["set-sink-input-volume", "41", "32768"]) => {
                    self.writes += 1;
                    self.raised = true;
                    Some(String::new())
                }
                ("pactl", ["set-sink-input-mute", "41", "1"]) => {
                    self.writes += 1;
                    self.muted = true;
                    Some(String::new())
                }
                _ => None,
            }
        }
    }

    fn visit() -> (AudioScope, Arc<std::sync::atomic::AtomicBool>) {
        (AudioScope { account: 17, login: 5, playing: Some(42), playing_revision: 8 },
            Arc::new(std::sync::atomic::AtomicBool::new(true)))
    }

    #[test]
    fn w52_mixer_confirmation_after_reorder_checks_birth_gain_and_mute() {
        for change in [TrackChange::Volume(50), TrackChange::Mute { was: false, set: true }] {
            for recycle in [false, true] {
                let mut state = State::default();
                let (scope, lease) = visit();
                state.replace_qam_audio_invocation(Some((scope, lease)));
                let mut backend = host::Host { exec: Pulse::default() };
                let before = backend.mixer_snapshot();
                let original = before.streams[0].pulse_receipt.unwrap();
                let intent = Intent::mixer_probe_fixture(Publication {
                    owner: Some(scope), backend: before.stream_backend.unwrap(), streams: &before.streams,
                }, change);
                backend.exec = Pulse { recycle, ..Default::default() };
                let now = Instant::now();
                assert!(state.admit_qam_mixer(
                    MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 100 },
                    QamMixerEndpoint::Track { id: "41".into(), original, app_identity: Default::default() },
                    change, (Some(25), Some(false)), now, now,
                ).accepted_request_id().is_some());
                let job = state.next_fast();
                let report = execute(&mut backend, &job, || true);
                assert_eq!((backend.exec.writes, backend.exec.lists), (1, CONFIRMATION_LAST_LIST));
                // Selected birth before/after each explicit verification; then
                // one bounded publication probe sweep and no extra birth probes.
                assert_eq!(backend.exec.birth_probes, [1, 1, 1, 1, 16, 0]);
                let sample = report.mixer.as_ref().unwrap();
                assert_eq!(sample.streams.len(), 17);
                let selected = sample.streams.iter().find(|row| row.stream_id == "41").unwrap();
                let levels = if change == TrackChange::Volume(50) {
                    (Some(50), Some(false))
                } else {
                    (Some(25), Some(true))
                };
                assert_eq!((selected.observed_pulse_volume(), selected.observed_pulse_mute()), levels);
                state.complete_fast(report);
                let receipt = state.qam_mixer_receipt.unwrap();
                if recycle {
                    assert!(receipt.is_rejected_stale());
                    assert_eq!(receipt.confirmed_levels(), None);
                } else {
                    assert_eq!(receipt.confirmed_levels(), Some(levels));
                }
            }
        }
    }

    #[test]
    fn w52_mixer_old_passive_visit_cannot_publish_to_identical_reopen() {
        let mut state = State::default();
        state.replace_qam_audio_invocation(Some(visit()));
        state.queued.read_mixer = true;
        let (job, ag, lg) = state.next_slow();
        assert_eq!(job.mixer_priority(), Some(PulsePriority::Playing(visit().0)));
        let mut backend = host::Host { exec: Pulse::default() };
        let report = execute(&mut backend, &job, || true);
        assert!(report.mixer.is_some());
        state.replace_qam_audio_invocation(Some(visit()));
        assert_eq!(job.mixer_priority(), None);
        state.complete_slow(report, ag, lg);
        assert!(state.report.mixer.is_none());

        // A revoked visit retained in shared state must not block ordinary reads.
        state.qam_audio_owner.as_ref().unwrap().1.store(false, Ordering::Release);
        state.queued.read_mixer = true;
        let (next, ag, lg) = state.next_slow();
        assert_eq!(next.mixer_priority(), None);
        state.complete_slow(execute(&mut backend, &next, || true), ag, lg);
        assert!(state.report.mixer.is_some());
    }
}

#[cfg(test)]
mod w52_m24f_track_route_tests {
    use super::*;

    fn endpoint(index: u32, name: &str) -> Output {
        Output { target: Target::Pulse { index, name: name.into() }, label: "Synthetic".into() }
    }

    fn mixer() -> MixerSnapshot {
        let stream = |id: &str, serial, pid, app, gain, muted| AppAudioStream {
            app_identity: Default::default(),
            stream_id: id.into(), app_name: "Same-name synthetic".into(),
            binary_name: "fixture-player".into(), app_id: Some(app), secure_pid: Some(pid),
            volume_pct: gain, muted, pulse_receipt: Some(PulseStreamReceipt {
                sink: 9, serial, game: Some(app), process_pid: Some(pid), secure_pid: Some(pid),
                observed_gain: true, observed_mute: Some(muted),
                track_owner: Some(audio_mixer::PulseTrackOwner {
                    daemon_cookie: 11, process_start: u64::from(pid) + 100, sink_serial: 90,
                }),
            }),
        };
        MixerSnapshot {
            streams: vec![stream("41", 74, 19, 42, 25, false),
                stream("42", 75, 20, 42, 60, true),
                stream("43", 76, 21, 43, 80, false)],
            stream_backend: Some(StreamBackend::ObservedPulseSinkInput),
            mic_target: Some(Target::Wire { id: 3, serial: 99, name: "synthetic-mic".into() }),
            mic_source_id: Some("wire:3:99:synthetic-mic".into()),
            mic_volume_pct: Some(31), mic_muted: Some(false),
            ..Default::default()
        }
    }

    fn state_with_mixer(now: Instant) -> (State, AudioScope, MixerSnapshot) {
        let mut state = State::default();
        state.refresh.last = Some(now);
        state.audio_at = Some(now);
        state.audio_prefs_override = Some(AudioUiPrefs::default());
        let speaker = endpoint(9, "synthetic-internal");
        let bt = endpoint(17, "synthetic-bluetooth");
        state.report.audio = Some(Audio {
            current: speaker.clone(), outputs: vec![speaker, bt], volume: 71, muted: false,
        });
        let scope = AudioScope { account: 17, login: 5, playing: Some(42), playing_revision: 8 };
        state.replace_qam_audio_invocation(Some((scope, Arc::new(std::sync::atomic::AtomicBool::new(true)))));
        let snapshot = mixer();
        state.report.mixer = Some(snapshot.clone());
        state.mixer_at = Some(now);
        (state, scope, snapshot)
    }

    #[test]
    fn w52_m24f_route_cutover_revokes_track_ticket_keeps_master_and_revalidates_new_birth() {
        for change in [TrackChange::Volume(50), TrackChange::Mute { was: false, set: true }] {
            let now = Instant::now();
            let (mut state, scope, snapshot) = state_with_mixer(now);
            let original = snapshot.streams[0].pulse_receipt.unwrap();
            let intent = Intent::mixer_probe_fixture(Publication {
                owner: Some(scope), backend: snapshot.stream_backend.unwrap(), streams: &snapshot.streams,
            }, change);
            let endpoint = QamMixerEndpoint::Track { id: "41".into(), original, app_identity: Default::default() };
            assert!(state.admit_qam_mixer(
                MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 100 },
                endpoint.clone(), change, (Some(25), Some(false)), now, now,
            ).accepted_request_id().is_some());
            let old_job = state.next_fast();
            let old_ticket = old_job.qam_mixer_ticket.as_ref().unwrap();
            assert!(old_job.track_route_live(old_ticket));
            let audio = state.report.audio.as_ref().unwrap().clone();
            // Exact ordinary master changes and reordered output inventory
            // are independent of stream identity and retain this track lease.
            let mut reordered = audio.clone();
            reordered.outputs.reverse();
            reordered.volume = 49;
            reordered.muted = true;
            assert!(same_track_output_inventory(Some(&audio), Some(&reordered)));
            state.complete_job(Job { read_audio: true, ..Default::default() },
                Report { audio: Some(reordered.clone()), ..Default::default() }, None);
            assert!(old_job.track_route_live(old_ticket));
            let mut level_only = reordered.clone();
            level_only.outputs.clear();
            state.complete_job(Job { read_levels: true, ..Default::default() },
                Report { audio: Some(level_only), ..Default::default() }, None);
            assert!(old_job.track_route_live(old_ticket), "partial master read is not a route cutover");
            // A Bluetooth/current sink cutover retires the sampled stream even
            // when the completed switch no longer appears in switching().
            let mut moved = reordered;
            moved.current = audio.outputs[1].clone();
            state.complete_job(Job { read_audio: true, ..Default::default() },
                Report { audio: Some(moved.clone()), ..Default::default() }, None);
            assert!(!state.switching());
            assert!(!old_job.track_route_live(old_ticket));
            let lost = state.cached_at(Instant::now());
            assert!(lost.controls.app_streams.is_empty());
            assert_eq!(lost.volume_percent, Some(49));
            assert_eq!(lost.mic_volume_percent, Some(31));
            assert!(lost.controls.qam_mixer_receipt().unwrap().is_rejected_stale());
            let mut fresh = snapshot.clone();
            let row = &mut fresh.streams[0];
            row.pulse_receipt = Some(PulseStreamReceipt {
                sink: 17, serial: 177,
                track_owner: Some(audio_mixer::PulseTrackOwner { sink_serial: 91, ..original.track_owner.unwrap() }),
                ..original
            });
            row.volume_pct = 37;
            row.muted = true;
            row.pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
            fresh.streams.swap(0, 2); // media and another same-name game sibling
            assert!(endpoint.observe(&fresh).is_none());
            state.complete_mixer(&old_job, Some(old_ticket.report(now, true, Some(&snapshot))),
                Some(snapshot.clone()), Some(now), None);
            let observed = state.mixer_track_floor.unwrap() + Duration::from_millis(1);
            state.complete_mixer(&Job { read_mixer: true, ..Default::default() }, None,
                Some(fresh.clone()), Some(observed), None);
            let actual = state.cached_at(observed);
            assert_eq!(actual.controls.app_streams, fresh.streams);
            assert!(actual.controls.qam_mixer_receipt().unwrap().is_rejected_stale());
            assert_eq!(actual.volume_percent, Some(49));
            // Disappearing Bluetooth route cannot bring back the pre-loss row.
            let mut disappeared = moved;
            disappeared.current = audio.current.clone();
            disappeared.outputs = vec![audio.current];
            assert!(!same_track_output_inventory(state.report.audio.as_ref(), Some(&disappeared)));
            state.complete_job(Job { read_audio: true, ..Default::default() },
                Report { audio: Some(disappeared), ..Default::default() }, None);
            assert!(!state.track_sample_current(state.mixer_track_floor.unwrap()));
        }
    }

    #[test]
    fn m24p_late_track_completion_and_unpainted_round_trip_keep_current_sample() {
        for change in [TrackChange::Volume(50), TrackChange::Mute { was: false, set: true }] {
            let start = Instant::now();
            let (mut state, scope, original) = state_with_mixer(start);
            let endpoint = QamMixerEndpoint::Track {
                id: "41".into(),
                original: original.streams[0].pulse_receipt.unwrap(),
                app_identity: original.streams[0].app_identity.clone(),
            };
            let intent = Intent::mixer_probe_fixture(Publication {
                owner: Some(scope), backend: original.stream_backend.unwrap(), streams: &original.streams,
            }, change);
            assert!(state.admit_qam_mixer(
                MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 80 },
                endpoint, change, (Some(25), Some(false)), start, start,
            ).accepted_request_id().is_some());
            let job = state.next_fast();
            let ticket = job.qam_mixer_ticket.as_ref().unwrap();
            let old_at = start + Duration::from_millis(1);
            let new_at = start + Duration::from_millis(2);
            let mut old_after = original.clone();
            match change {
                TrackChange::Volume(want) => old_after.streams[0].volume_pct = want,
                TrackChange::Mute { set, .. } => {
                    old_after.streams[0].muted = set;
                    old_after.streams[0].pulse_receipt.as_mut().unwrap().observed_mute = Some(set);
                }
            }
            let reply = ticket.report(old_at, true, Some(&old_after));
            assert!(reply.confirmed_levels().is_some());
            let before_revision = state.mixer_track_revision;
            let mut newer = original.clone();
            newer.streams[0].volume_pct = 37;
            let read = Job { read_mixer: true, ..Default::default() };
            state.complete_mixer(&read, None, Some(newer.clone()), Some(new_at), None);
            assert_eq!(state.mixer_track_revision, before_revision, "a level read is not a route cutover");
            state.complete_mixer(&job, Some(reply.clone()), Some(old_after.clone()), Some(old_at), None);
            assert!(state.qam_mixer_receipt.as_ref().unwrap().is_rejected_stale());
            assert_eq!(state.report.mixer.as_ref().unwrap().streams, newer.streams);
            assert_eq!(state.mixer_at, Some(new_at));

            // A -> removed/rebuilt -> A while the UI has not painted. Old
            // tickets stay terminal, the generation records the lost route,
            // and current levels come solely from the new independent sample.
            let mut gone = newer.clone();
            gone.streams.remove(0);
            let gap_at = start + Duration::from_millis(3);
            state.complete_mixer(&read, None, Some(gone), Some(gap_at), None);
            assert_ne!(state.mixer_track_revision, before_revision);
            let returned_at = start + Duration::from_millis(4);
            state.complete_mixer(&read, None, Some(newer.clone()), Some(returned_at), None);
            state.complete_mixer(&job, Some(reply), Some(old_after), Some(old_at), None);
            let published = state.cached_at(returned_at);
            assert_eq!(published.controls.app_streams, newer.streams);
            assert_ne!(published.controls.track_route_revision(), before_revision);
            assert!(published.controls.qam_mixer_receipt().unwrap().is_rejected_stale());
            assert_eq!(published.volume_percent, Some(71));
            assert_eq!(published.mic_volume_percent, Some(31));
        }
    }

    #[test]
    fn w53_m28y_unpainted_mono_round_trip_revokes_old_draw_not_current_levels() {
        let now = Instant::now();
        let (mut state, scope, original) = state_with_mixer(now);
        let painted = state.cached_at(now).controls.track_route_revision();
        assert!(state.drawn_track_sample(painted, now).is_some());

        let change = TrackChange::Mute { was: false, set: true };
        let intent = Intent::mixer_probe_fixture(Publication {
            owner: Some(scope), backend: original.stream_backend.unwrap(), streams: &original.streams,
        }, change);
        let endpoint = QamMixerEndpoint::Track {
            id: "41".into(),
            original: original.streams[0].pulse_receipt.unwrap(),
            app_identity: original.streams[0].app_identity.clone(),
        };
        assert!(state.admit_qam_mixer(
            MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 100 },
            endpoint, change, (Some(25), Some(false)), now, now,
        ).accepted_request_id().is_some());
        let old_job = state.next_fast();
        let old_ticket = old_job.qam_mixer_ticket.as_ref().unwrap();

        // No paint or intermediate stream list; the Mono worker supplied a
        // later settled timestamp and the independent mixer still sees A.
        let settled = now + Duration::from_millis(1);
        let sampled = settled + Duration::from_millis(1);
        state.observe_mono_track_cutover(Some(settled));
        let read = Job { read_mixer: true, ..Default::default() };
        state.complete_mixer(&read, None, Some(original.clone()), Some(sampled), None);
        let refreshed = state.cached_at(sampled);
        let current = refreshed.controls.track_route_revision();
        assert_ne!(current, painted);
        assert!(!old_job.track_route_live(old_ticket));
        assert!(state.drawn_track_sample(painted, sampled).is_none());
        assert!(state.drawn_track_sample(current, sampled).is_some());
        assert_eq!(refreshed.controls.app_streams, original.streams);

        // Real current gains and mute may change independently. A late
        // completion from the previous gesture cannot publish or clear them.
        let mut newer = original.clone();
        newer.streams[0].volume_pct = 47;
        newer.streams[0].muted = true;
        newer.streams[0].pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
        let updated = sampled + Duration::from_millis(1);
        state.observe_mono_track_cutover(Some(settled));
        state.complete_mixer(&read, None, Some(newer.clone()), Some(updated), None);
        state.complete_mixer(&old_job, Some(old_ticket.report(now, false, Some(&original))),
            Some(original), Some(now), None);
        let shown = state.cached_at(updated);
        assert_eq!(shown.controls.track_route_revision(), current);
        assert_eq!(shown.controls.app_streams, newer.streams);
        assert!(shown.controls.qam_mixer_receipt().unwrap().is_rejected_stale());
        assert_eq!(shown.volume_percent, Some(71));
        assert_eq!(shown.mic_volume_percent, Some(31));
    }

    #[test]
    fn w52_m24f_observed_stream_gap_permanently_retires_queued_receipt() {
        let now = Instant::now();
        let (mut state, scope, snapshot) = state_with_mixer(now);
        let original = snapshot.streams[0].pulse_receipt.unwrap();
        let change = TrackChange::Volume(50);
        let intent = Intent::mixer_probe_fixture(Publication {
            owner: Some(scope), backend: snapshot.stream_backend.unwrap(), streams: &snapshot.streams,
        }, change);
        assert!(state.admit_qam_mixer(
            MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 100 },
            QamMixerEndpoint::Track { id: "41".into(), original, app_identity: Default::default() },
            change, (Some(25), Some(false)), now, now,
        ).accepted_request_id().is_some());
        let job = state.next_fast();
        let ticket = job.qam_mixer_ticket.as_ref().unwrap();
        let mut gap = snapshot.clone();
        gap.streams.remove(0);
        let read = Job { read_mixer: true, ..Default::default() };
        state.complete_mixer(&read, None, Some(gap), Some(now + Duration::from_millis(1)), None);
        assert!(!job.track_route_live(ticket));
        let later = now + Duration::from_millis(2);
        state.complete_mixer(&read, None, Some(snapshot.clone()), Some(later), None);
        assert_eq!(state.cached_at(later).controls.app_streams, snapshot.streams);
        assert!(state.cached_at(later).controls.qam_mixer_receipt().unwrap().is_rejected_stale());
    }

    #[test]
    fn w53_m42b_mixer_lost_level_proof_retires_only_its_ticket_and_ignores_late_readback() {
        for (lost_gain, initially_confirmed) in [(true, false), (false, false), (true, true)] {
            let now = Instant::now();
            let (mut state, scope, original) = state_with_mixer(now);
            let change = TrackChange::Volume(50);
            let intent = Intent::mixer_probe_fixture(Publication {
                owner: Some(scope),
                backend: original.stream_backend.unwrap(),
                streams: &original.streams,
            }, change);
            let endpoint = QamMixerEndpoint::Track {
                id: "41".into(),
                original: original.streams[0].pulse_receipt.unwrap(),
                app_identity: original.streams[0].app_identity.clone(),
            };
            let admitted_rev = state.mixer_track_revision;
            assert!(state.admit_qam_mixer(
                MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 100 },
                endpoint, change, (Some(25), Some(false)), now, now,
            ).accepted_request_id().is_some());
            let job = state.next_fast();
            let ticket = job.qam_mixer_ticket.as_ref().unwrap();
            let read = Job { read_mixer: true, ..Default::default() };
            let at = |ms| now + Duration::from_millis(ms);

            let mut worker_read = original.clone();
            worker_read.streams[0].volume_pct = 50;
            let late_receipt = ticket.report(at(1), true, Some(&worker_read));
            assert_eq!(late_receipt.confirmed_levels(), Some((Some(50), Some(false))));
            if initially_confirmed {
                state.complete_mixer(&job, Some(late_receipt.clone()), Some(worker_read.clone()), Some(at(1)), None);
                assert_eq!(state.qam_mixer_receipt.as_ref().unwrap().confirmed_levels(), Some((Some(50), Some(false))));
            }

            // The other same-name stream is not the ticket's endpoint.
            // A mere value change (and even an unrelated track exit) is not a cutover for #41.
            let mut peer_change = if initially_confirmed { worker_read.clone() } else { original.clone() };
            assert_eq!(peer_change.streams[0].app_name, peer_change.streams[1].app_name);
            peer_change.streams[1].volume_pct = 63;
            peer_change.streams.pop();
            state.complete_mixer(&read, None, Some(peer_change.clone()), Some(at(2)), None);
            assert!(job.track_route_live(ticket));
            assert!(state.track_continuous_since(admitted_rev, 41));
            assert!(state.track_continuous_since(admitted_rev, 42));
            assert!(!state.track_continuous_since(admitted_rev, 43));

            let mut gap = peer_change.clone();
            let row = gap.streams[0].pulse_receipt.as_mut().unwrap();
            if lost_gain {
                row.observed_gain = false;
            } else {
                row.observed_mute = None;
            }
            assert!(ticket.receipt.endpoint.observe(&gap).is_some(), "identity survives this partial sample");
            state.complete_mixer(&read, None, Some(gap), Some(at(3)), None);
            assert!(!job.track_route_live(ticket), "missing observed level must revoke the retired track's lease");
            assert!(state.qam_mixer_receipt.as_ref().unwrap().is_rejected_stale());
            assert!(!state.track_continuous_since(admitted_rev, 41));
            assert!(state.track_continuous_since(admitted_rev, 42));

            let mut recovered = peer_change;
            recovered.streams[0].volume_pct = 58;
            state.complete_mixer(&read, None, Some(recovered.clone()), Some(at(4)), None);
            let mut later = worker_read;
            later.streams[1].volume_pct = 60;
            state.complete_mixer(&job, Some(late_receipt), Some(later), Some(at(5)), None);
            assert!(state.qam_mixer_receipt.as_ref().unwrap().is_rejected_stale());
            assert_eq!(state.report.mixer.as_ref().unwrap().streams, recovered.streams);
        }
    }

    #[test]
    fn w53_m29f_multidevice_real_identity_and_container_handoff_retire_track_route() {
        use audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        let now = Instant::now();
        let (mut state, scope, mut original) = state_with_mixer(now);
        let audio = state.report.audio.as_ref().unwrap().clone();
        let tagged = |app: &str| {
            let raw = format!(
                "Sink Input #41\nSink: 9\nProperties:\n\t\tapplication.id = \"{app}\"\n"
            );
            audio_mixer::parse_pactl_list_sink_inputs(&raw)[0].app_identity.clone()
        };
        original.streams[0].app_identity = tagged("org.fixture.ContainerA");
        state.report.mixer = Some(original.clone());
        let painted = state.cached_at(now).controls.track_route_revision();
        let change = TrackChange::Mute { was: false, set: true };
        let intent = Intent::mixer_probe_fixture(Publication {
            owner: Some(scope), backend: original.stream_backend.unwrap(), streams: &original.streams,
        }, change);
        let endpoint = QamMixerEndpoint::Track {
            id: "41".into(),
            original: original.streams[0].pulse_receipt.unwrap(),
            app_identity: original.streams[0].app_identity.clone(),
        };
        assert!(state.admit_qam_mixer(
            MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 100 },
            endpoint, change, (Some(25), Some(false)), now, now,
        ).accepted_request_id().is_some());
        let job = state.next_fast();
        let ticket = job.qam_mixer_ticket.as_ref().unwrap();

        let epoch = host::settings_output_epoch();
        let server = SettingsAudioServer { cookie: 13, socket_device: 11, socket_inode: 12 };
        let make_proof = |serial_bt: u64, serial_spk: u64, sampled_at: Instant| QamPulseRoute {
            peer: "unix:/fixture/pulse/native".into(),
            server,
            epoch,
            sampled_at,
            current: audio.current.target.clone(),
            sinks: vec![
                QamPulseSink {
                    identity: SettingsAudioTarget {
                        server, kind: SettingsAudioKind::Output, index: 9,
                        serial: serial_spk, name: "synthetic-internal".into(),
                    },
                    active_port: None, selectable_ports: vec![],
                },
                QamPulseSink {
                    identity: SettingsAudioTarget {
                        server, kind: SettingsAudioKind::Output, index: 17,
                        serial: serial_bt, name: "synthetic-bluetooth".into(),
                    },
                    active_port: None, selectable_ports: vec![],
                },
            ],
        };
        let qam_read = Job {
            read_audio: true, qam_pulse_invocation: Some(state.qam_invocation_generation),
            ..Default::default()
        };
        // Initial multi-device proof and unchanged periodic refresh keep the route.
        state.complete_job(qam_read.clone(), Report {
            audio: Some(audio.clone()), qam_pulse: Some(make_proof(31, 41, Instant::now())),
            ..Default::default()
        }, None);
        assert_eq!(state.mixer_track_revision, painted);
        assert!(job.track_route_live(ticket));
        state.complete_job(qam_read.clone(), Report {
            audio: Some(audio.clone()), qam_pulse: Some(make_proof(31, 41, Instant::now())),
            ..Default::default()
        }, None);
        assert_eq!(state.mixer_track_revision, painted);
        assert!(job.track_route_live(ticket));

        // Same legacy indices/names, but one device's real serial changed:
        // must retire per-app track route and pending ticket immediately.
        state.complete_job(qam_read.clone(), Report {
            audio: Some(audio.clone()), qam_pulse: Some(make_proof(32, 41, Instant::now())),
            ..Default::default()
        }, None);
        assert_ne!(state.mixer_track_revision, painted);
        assert!(!job.track_route_live(ticket));
        assert!(state.qam_mixer_receipt.as_ref().unwrap().is_rejected_stale());
        assert!(state.drawn_track_sample(painted, Instant::now()).is_none());

        // Fresh sample after retirement, then loss of multi-device witness retires again.
        let recovered_at = state.mixer_track_floor.unwrap() + Duration::from_millis(1);
        let read_mixer = Job { read_mixer: true, ..Default::default() };
        state.complete_mixer(&read_mixer, None, Some(original.clone()), Some(recovered_at), None);
        let rev_after_serial = state.cached_at(recovered_at).controls.track_route_revision();
        assert!(state.drawn_track_sample(rev_after_serial, recovered_at).is_some());
        state.complete_job(qam_read, Report {
            audio: Some(audio), qam_pulse: None, ..Default::default()
        }, None);
        assert_ne!(state.mixer_track_revision, rev_after_serial);
        assert!(state.drawn_track_sample(rev_after_serial, recovered_at).is_none());

        // Unpainted container identity handoff (A -> B -> A) retires old draw revision.
        let after_loss = state.mixer_track_floor.unwrap().max(recovered_at) + Duration::from_millis(1);
        state.complete_mixer(&read_mixer, None, Some(original.clone()), Some(after_loss), None);
        let rev_a = state.cached_at(after_loss).controls.track_route_revision();
        let mut container_b = original.clone();
        container_b.streams[0].app_identity = tagged("org.fixture.ContainerB");
        state.complete_mixer(&read_mixer, None, Some(container_b), Some(after_loss + Duration::from_millis(1)), None);
        let rev_b = state.mixer_track_revision;
        assert_ne!(rev_b, rev_a);
        let returned_at = after_loss + Duration::from_millis(2);
        state.complete_mixer(&read_mixer, None, Some(original.clone()), Some(returned_at), None);
        let shown = state.cached_at(returned_at);
        assert_ne!(shown.controls.track_route_revision(), rev_a);
        assert_ne!(shown.controls.track_route_revision(), rev_b);
        assert!(state.drawn_track_sample(rev_a, returned_at).is_none());
        assert!(state.drawn_track_sample(shown.controls.track_route_revision(), returned_at).is_some());
        assert_eq!(shown.controls.app_streams, original.streams);
        assert_eq!(shown.volume_percent, Some(71));
        assert_eq!(shown.mic_volume_percent, Some(31));
    }

    #[test]
    fn w53_controls_tail_track_loss_and_probe_targets_keep_scope_and_continuity() {
        let now = Instant::now();
        let (mut state, scope, original) = state_with_mixer(now);
        let rev0 = state.cached_at(now).controls.track_route_revision();
        let global0 = state.cached_at(now).controls.global_track_route_revision();

        // Removing unrelated tail stream #43 bumps track_route_revision for #43 only;
        // global_track_route_revision stays unchanged and stream #41 remains continuous.
        let mut without_tail = original.clone();
        without_tail.streams.retain(|s| s.stream_id != "43");
        let t1 = now + Duration::from_millis(1);
        let read = Job { read_mixer: true, ..Default::default() };
        state.complete_mixer(&read, None, Some(without_tail.clone()), Some(t1), None);
        let status1 = state.cached_at(t1);
        assert_ne!(status1.controls.track_route_revision(), rev0);
        assert_eq!(status1.controls.global_track_route_revision(), global0);
        assert_eq!(status1.controls.lost_tracks_since(rev0), vec![43]);
        assert!(state.drawn_track_sample_for(rev0, 41, t1).is_some(),
            "untouched stream 41 stays admissible across unrelated tail exit");
        assert!(state.drawn_track_sample_for(rev0, 43, t1).is_none(),
            "lost tail stream 43 must never stay admissible");

        // Real global route cutover advances global_track_route_revision and retires #41 too.
        let t2 = t1 + Duration::from_millis(1);
        state.retire_track_route(t2);
        let t3 = t2 + Duration::from_millis(1);
        state.complete_mixer(&read, None, Some(without_tail), Some(t3), None);
        assert!(state.cached_at(t3).controls.global_track_route_revision() > global0);
        assert!(state.drawn_track_sample_for(rev0, 41, t3).is_none());

        // Visit-scoped read-only probe targets attach to passive mixer reads even without
        // a running game, and retire immediately when the visit lease is revoked.
        let non_game_scope = AudioScope { playing: None, ..scope };
        let lease = Arc::new(std::sync::atomic::AtomicBool::new(true));
        state.replace_qam_audio_invocation(Some((non_game_scope, Arc::clone(&lease))));
        let target = MixerProbeTarget { index: 116, serial: 1160, sink: 9, pid: 116 };
        state.qam_mixer_probe_targets = Some((non_game_scope, Arc::clone(&lease), vec![target]));
        state.queued.read_mixer = true;
        let (job, _, _) = state.next_slow();
        assert_eq!(job.mixer_priority(), Some(PulsePriority::MixerVisible {
            scope: non_game_scope,
            targets: vec![target],
        }));
        lease.store(false, Ordering::Release);
        assert_eq!(job.mixer_priority(), None);
    }
}

#[cfg(test)]
mod w28_qam_master_output_tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        reads: std::collections::VecDeque<Audio>,
        selections: Vec<Target>,
        volumes: Vec<(Target, u8)>,
        accept: bool,
    }

    impl Backend for Fake {
        fn audio(&mut self) -> Option<Audio> { self.reads.pop_front() }
        fn select(&mut self, target: &Target) -> bool {
            self.selections.push(target.clone());
            self.accept
        }
        fn set_volume(&mut self, target: &Target, value: u8) -> bool {
            self.volumes.push((target.clone(), value));
            self.accept
        }
        fn set_mute(&mut self, _: &Target, _: bool) -> bool { panic!("never implicitly mute/unmute") }
        fn light(&mut self) -> Option<Light> { None }
        fn set_light(&mut self, _: &Backlight, _: u32) -> bool { panic!("audio fixture never touches backlight") }
        fn telemetry(&mut self) -> Health { Health::default() }
    }

    fn output(index: u32) -> Output {
        Output { target: Target::Pulse { name: format!("fixture-{index}"), index }, label: "same label".into() }
    }

    fn snapshot(id: u32, volume: u16, muted: bool) -> Audio {
        Audio { current: output(id), outputs: [1, 2, 3].into_iter().map(output).collect(), volume, muted }
    }

    fn owner() -> (AudioScope, Arc<std::sync::atomic::AtomicBool>) {
        (AudioScope { account: 1, login: 2, playing: Some(3), playing_revision: 4 },
            Arc::new(std::sync::atomic::AtomicBool::new(true)))
    }

    fn state() -> State {
        let mut state = State::default();
        state.replace_qam_audio_invocation(Some(owner()));
        state.report.audio = Some(snapshot(1, 25, false));
        state
    }

    fn admit_switch(state: &mut State, from: u32, to: u32) -> Result<QamOutputKey, QamOutputOutcome> {
        let old = output(from);
        let next = output(to);
        state.admit_qam_output(state.qam_route_generation, &old, &next, None,
            Request::Switch { from: old.target.clone(), to: next.target.clone() }, Instant::now())
    }

    #[test]
    fn w28_qam_output_actual_readback_and_failed_write_are_separate_from_mixer() {
        for (accepted, final_id, expected) in [
            (true, 2, QamOutputOutcome::Confirmed),
            (true, 1, QamOutputOutcome::Unconfirmed),
            (false, 2, QamOutputOutcome::Unconfirmed),
        ] {
            let mut s = state();
            let k = admit_switch(&mut s, 1, 2).unwrap();
            assert_eq!(s.cached().controls.qam_output_outcome(&k), Some(QamOutputOutcome::Pending));
            assert_eq!(admit_switch(&mut s, 1, 3), Err(QamOutputOutcome::Pending));
            let job = s.next_fast();
            let after = snapshot(final_id, 12, true);
            let mut fake = Fake { reads: [snapshot(1, 25, false), after.clone()].into(),
                accept: accepted, ..Default::default() };
            let report = super::execute(&mut fake, &job, || true);
            assert_eq!(fake.selections.as_slice(), &[output(2).target]);
            assert!(fake.volumes.is_empty());
            s.complete_fast(report);
            let c = s.cached().controls;
            assert_eq!(c.current, Some(after.current));
            assert_eq!(c.qam_output_levels(), Some((12, true)));
            assert_eq!(c.qam_output_outcome(&k), Some(expected));
            assert!(c.qam_mixer_receipt().is_none());
            let mut other = k.clone();
            other.to = output(3);
            assert_eq!(c.qam_output_outcome(&other), None);
            other = k.clone();
            other.route = other.route.wrapping_add(1);
            assert_eq!(c.qam_output_outcome(&other), None);
            other = k.clone();
            other.id += 1;
            assert_eq!(c.qam_output_outcome(&other), None);
        }
    }

    #[test]
    fn w28_qam_output_reordered_hotplug_revokes_old_write_and_reply() {
        let mut s = state();
        let k = admit_switch(&mut s, 1, 2).unwrap();
        let job = s.next_fast();
        s.complete_job(Job { read_audio: true, ..Job::default() },
            Report { audio: Some(snapshot(3, 46, false)), ..Report::default() }, None);
        assert_eq!(s.cached().controls.qam_output_outcome(&k), Some(QamOutputOutcome::Stale));
        let mut fake = Fake { reads: [snapshot(1, 25, false)].into(), accept: true, ..Default::default() };
        let report = super::execute(&mut fake, &job, || true);
        assert!(report.audio_error && fake.selections.is_empty());
        s.complete_fast(report);
        assert_eq!(s.cached().controls.current, Some(output(3)));
        let newer = admit_switch(&mut s, 3, 2).unwrap();
        assert_ne!(k, newer);
        assert_eq!(s.cached().controls.qam_output_outcome(&k), None);
        assert_eq!(s.cached().controls.qam_output_outcome(&newer), Some(QamOutputOutcome::Pending));
        s.replace_qam_audio_invocation(Some(owner()));
        assert_eq!(s.cached().controls.qam_output_outcome(&newer), None);
    }

    #[test]
    fn w53_m43h_route_recovery_does_not_publish_an_older_fast_observation() {
        use audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};

        for old in [Some(snapshot(1, 25, false)), None] {
            let mut s = state();
            s.audio_prefs_override = Some(AudioUiPrefs::default());
            s.report.audio = Some(snapshot(2, 45, false));
            // Close/reopen retains only the new QAM invocation. The fast poll
            // can still finish after a hotplug has removed and restored its sink.
            s.replace_qam_audio_invocation(Some(owner()));
            let now = Instant::now();
            let fast_at = now - Duration::from_millis(30);
            s.queued.read_levels = true;
            assert!(s.next_fast().read_levels);
            let gone_at = now - Duration::from_millis(20);
            s.complete_job(Job { read_audio: true, ..Job::default() },
                Report { audio_route_sampled_at: Some(gone_at), ..Report::default() }, None);
            assert!(s.report.audio.is_none());

            let fresh_at = now - Duration::from_millis(10);
            let restored = snapshot(2, 63, true);
            let proof = SettingsOutputWitness {
                target: SettingsAudioTarget {
                    server: SettingsAudioServer { cookie: 1, socket_device: 2, socket_inode: 3 },
                    kind: SettingsAudioKind::Output, index: 2, serial: 42,
                    name: "fixture-2".into(),
                },
                port: Some("synthetic".into()), managed: restored.current.target.clone(),
                host_epoch: Controls::settings_output_epoch(), observed_at: fresh_at,
            };
            s.queued.read_settings_output = true;
            s.queued.read_audio = true;
            let (read, ag, lg) = s.next_slow();
            assert!(read.read_settings_output);
            s.complete_slow(Report { audio: Some(restored.clone()),
                audio_route_sampled_at: Some(fresh_at), settings_output: Some(proof.clone()),
                ..Report::default() }, ag, lg);
            let generation = s.settings_output_generation;
            let lease = s.settings_output_lease.clone().unwrap();
            s.complete_fast(Report { audio: old, audio_route_sampled_at: Some(fast_at),
                ..Report::default() });
            assert_eq!(s.report.audio.as_ref(), Some(&restored));
            assert_eq!(s.report.settings_output.as_ref(), Some(&proof));
            assert_eq!(s.settings_output_generation, generation);
            assert!(lease.live());
            assert_eq!(s.cached().controls.qam_output_levels(), Some((63, true)));
            assert!(!s.qam_output_busy());

            // A genuinely newer failed attempt must still withdraw the old
            // proof. An earlier success delivered afterward cannot revive it.
            s.queued.read_levels = true;
            assert!(s.next_fast().read_levels);
            s.complete_job(Job { read_audio: true, ..Job::default() },
                Report { audio_route_sampled_at: Some(now), ..Report::default() }, None);
            assert!(!lease.live());
            s.complete_fast(Report { audio: Some(restored), audio_route_sampled_at: Some(fresh_at),
                ..Report::default() });
            assert!(s.report.audio.is_none() && s.report.settings_output.is_none());
        }
    }

    #[test]
    fn w53_m43h_late_output_write_retires_only_its_receipt_and_retry_is_fresh() {
        let mut s = state();
        s.audio_prefs_override = Some(AudioUiPrefs::default());
        let now = Instant::now();
        let out = output(1);
        let request = |state: &mut State, before, to| {
            state.admit_qam_output(state.qam_route_generation, &out, &out, Some((before, false)),
                Request::Levels { target: out.target.clone(), volume: Some(to), mute: false }, now)
                .unwrap()
        };
        let old = request(&mut s, 25, 35);
        s.next_fast();
        s.complete_job(Job { read_audio: true, ..Job::default() },
            Report { audio: Some(snapshot(1, 48, false)),
                audio_route_sampled_at: Some(now - Duration::from_millis(10)), ..Report::default() }, None);
        s.complete_fast(Report { audio: Some(snapshot(1, 35, false)),
            audio_route_sampled_at: Some(now - Duration::from_millis(20)), ..Report::default() });
        assert_eq!(s.cached().controls.qam_output_levels(), Some((48, false)));
        assert_eq!(s.cached().controls.qam_output_outcome(&old), Some(QamOutputOutcome::Stale));
        assert!(s.queued.read_audio && s.queued.audio.is_none(), "read again without replaying write");

        let fresh = request(&mut s, 48, 55);
        s.next_fast();
        s.complete_fast(Report { audio: Some(snapshot(1, 55, false)),
            audio_route_sampled_at: Some(now), ..Report::default() });
        assert_eq!(s.cached().controls.qam_output_outcome(&old), None);
        assert_eq!(s.cached().controls.qam_output_outcome(&fresh), Some(QamOutputOutcome::Confirmed));
        assert_eq!(s.cached().controls.qam_output_levels(), Some((55, false)));
    }

    #[test]
    fn m48a_qam_volume_reopen_rejects_old_write_then_admits_fresh_step_and_undo() {
        let mut s = state();
        s.audio_prefs_override = Some(AudioUiPrefs::default());
        let out = output(1);
        let request = |s: &mut State, before, desired| {
            s.admit_qam_output(s.qam_route_generation, &out, &out, Some((before, false)),
                Request::Levels { target: out.target.clone(), volume: Some(desired), mute: false },
                Instant::now())
        };

        let first = request(&mut s, 25, 35).unwrap();
        let first_job = s.next_fast();
        assert_eq!(request(&mut s, 25, 45), Err(QamOutputOutcome::Pending),
            "repeat must not queue a second write before the first readback");
        let mut fake = Fake { reads: [snapshot(1, 25, false), snapshot(1, 35, false)].into(),
            accept: true, ..Default::default() };
        let delayed = super::execute(&mut fake, &first_job, || true);
        assert_eq!(fake.volumes, vec![(out.target.clone(), 35)]);
        assert!(!delayed.audio_error);

        s.replace_qam_audio_invocation(None);
        s.replace_qam_audio_invocation(Some(owner()));
        let Some(Request::QamOutput { ticket, .. }) = first_job.audio.as_ref() else {
            panic!("scoped volume write expected");
        };
        assert!(!ticket.live(Instant::now()), "closing retires the shared old worker lease");
        assert_eq!(s.cached().controls.qam_output_outcome(&first), None);
        assert_eq!(request(&mut s, 25, 45), Err(QamOutputOutcome::Pending));
        s.complete_fast(delayed);
        assert_eq!(s.cached().controls.qam_output_levels(), Some((25, false)),
            "an old successful write receipt must not populate the reopened page");
        assert_eq!(s.cached().controls.qam_output_outcome(&first), None);
        assert!(s.queued.read_audio && s.queued.audio.is_none(),
            "recover by observation, not replay");

        let (read, audio_gen, light_gen) = s.next_slow();
        assert!(read.read_audio && read.audio.is_none());
        s.complete_slow(Report { audio: Some(snapshot(1, 35, false)),
            audio_route_sampled_at: Some(Instant::now()), ..Report::default() },
            audio_gen, light_gen);
        assert_eq!(s.cached().controls.qam_output_levels(), Some((35, false)),
            "the new observation may legitimately reveal the physical write");
        assert_eq!(request(&mut s, 25, 45), Err(QamOutputOutcome::Stale),
            "pre-close readback cannot authorize a second write");
        for (before, desired) in [(35, 45), (45, 35)] {
            let key = request(&mut s, before, desired).unwrap();
            assert_ne!(key.invocation, first.invocation);
            let job = s.next_fast();
            let mut fake = Fake { reads: [snapshot(1, before, false),
                snapshot(1, u16::from(desired), false)].into(),
                accept: true, ..Default::default() };
            let report = super::execute(&mut fake, &job, || true);
            assert_eq!(fake.volumes, vec![(out.target.clone(), desired)]);
            s.complete_fast(report);
            let displayed = s.cached().controls;
            assert_eq!(displayed.qam_output_outcome(&key), Some(QamOutputOutcome::Confirmed));
            assert_eq!(displayed.qam_output_outcome(&first), None);
            assert_eq!(displayed.qam_output_levels(), Some((u16::from(desired), false)));
        }
    }

    #[test]
    fn m49w_qam_volume_failed_write_switch_and_reverse_use_verified_levels() {
        use std::sync::atomic::AtomicBool;

        let now = Instant::now();
        let invocation = Arc::new(AtomicBool::new(true));
        let route_a = Arc::new(AtomicBool::new(true));
        let route_b = Arc::new(AtomicBool::new(true));
        let ticket = |id, generation, index, route: &Arc<AtomicBool>, before, volume| {
            let out = output(index);
            Request::QamOutput {
                ticket: QamOutputTicket {
                    key: QamOutputKey {
                        id,
                        invocation: 1,
                        route: generation,
                        from: out.clone(),
                        to: out.clone(),
                    },
                    invocation: invocation.clone(),
                    route: route.clone(),
                    deadline: now + Duration::from_secs(1),
                    before: Some(before),
                    pulse_switch: None,
                },
                action: Box::new(Request::Levels {
                    target: out.target,
                    volume: Some(audio_mixer::clamp_volume_to_ceiling(volume, 72).min(100)),
                    mute: false,
                }),
            }
        };
        let run = |request: &Request, backend: &mut Fake| {
            let Request::QamOutput { ticket, .. } = request else { panic!("expected scoped request") };
            let (readback, ok) = adjust_audio(backend, request, ticket.before.is_some_and(|(_, muted)| muted), &|| ticket.live(now));
            (ticket.outcome(now, ok, readback.as_ref()), readback.unwrap())
        };

        let first = ticket(1, 10, 1, &route_a, (25, true), 99);
        let mut backend = Fake {
            reads: [snapshot(1, 25, true), snapshot(1, 72, true)].into(),
            ..Default::default()
        };
        let (receipt, actual) = run(&first, &mut backend);
        // A matching read alone must not turn an explicitly failed write into success.
        assert_eq!(receipt, QamOutputOutcome::Unconfirmed);
        assert_eq!((actual.current.target, actual.volume, actual.muted), (output(1).target, 72, true));
        assert_eq!(backend.volumes, [(output(1).target, 72)]);

        backend.accept = true;
        assert_eq!(output(1).label, output(2).label);
        let old_retry = ticket(2, 10, 1, &route_a, (72, true), 28);
        backend.reads.push_back(snapshot(2, 72, true));
        let (receipt, actual) = run(&old_retry, &mut backend);
        assert_eq!(receipt, QamOutputOutcome::Unconfirmed);
        assert_eq!((actual.current.target, actual.volume, actual.muted), (output(2).target, 72, true));
        assert_eq!(backend.volumes.len(), 1);

        route_a.store(false, Ordering::Release);
        backend.reads.push_back(snapshot(2, 72, true));
        assert_eq!(run(&old_retry, &mut backend).0, QamOutputOutcome::Stale);
        assert_eq!(backend.volumes.len(), 1);

        let down = ticket(3, 11, 2, &route_b, (72, true), 28);
        backend.reads.extend([snapshot(2, 72, true), snapshot(2, 28, true)]);
        let (receipt, actual) = run(&down, &mut backend);
        assert_eq!(receipt, QamOutputOutcome::Confirmed);
        assert_eq!((actual.current.target, actual.volume, actual.muted), (output(2).target, 28, true));

        let up_from_old_frame = ticket(4, 11, 2, &route_b, (72, true), 100);
        backend.reads.push_back(snapshot(2, 28, true));
        assert_eq!(run(&up_from_old_frame, &mut backend).0, QamOutputOutcome::Unconfirmed);
        assert_eq!(backend.volumes.len(), 2);

        let up = ticket(5, 11, 2, &route_b, (actual.volume, actual.muted), 100);
        backend.reads.extend([snapshot(2, 28, true), snapshot(2, 72, true)]);
        let (receipt, actual) = run(&up, &mut backend);
        assert_eq!(receipt, QamOutputOutcome::Confirmed);
        assert_eq!((actual.current.target, actual.volume, actual.muted), (output(2).target, 72, true));
        assert_eq!(backend.volumes, [(output(1).target, 72), (output(2).target, 28), (output(2).target, 72)]);
        assert!(backend.reads.is_empty());
        assert!(backend.selections.is_empty());
    }

    #[test]
    fn w28_qam_output_volume_before_mute_race_writes_nothing_and_reports_observed() {
        let mut s = state();
        let out = output(1);
        let k = s.admit_qam_output(s.qam_route_generation, &out, &out, Some((25, false)),
            Request::Levels { target: out.target.clone(), volume: Some(35), mute: false }, Instant::now()).unwrap();
        assert!(s.qam_output_busy(), "legacy coalescing cannot replace a scoped level write");
        let job = s.next_fast();
        let mut fake = Fake { reads: [snapshot(1, 25, true)].into(), accept: true, ..Default::default() };
        let report = super::execute(&mut fake, &job, || true);
        assert!(fake.volumes.is_empty() && fake.selections.is_empty());
        s.complete_fast(report);
        let c = s.cached().controls;
        assert_eq!(c.qam_output_levels(), Some((25, true)));
        assert_eq!(c.qam_output_outcome(&k), Some(QamOutputOutcome::Unconfirmed));
        assert!(!c.pending_audio && !s.qam_output_busy());
    }

    #[test]
    fn w28_qam_output_timed_out_lease_cannot_claim_success() {
        let mut s = state();
        let key = admit_switch(&mut s, 1, 2).unwrap();
        let Some(Request::QamOutput { ticket, .. }) = &mut s.queued.audio else { panic!("scoped request") };
        ticket.deadline = Instant::now() - Duration::from_secs(1);
        assert_eq!(s.cached().controls.qam_output_outcome(&key), Some(QamOutputOutcome::Unconfirmed));
        let job = s.next_fast();
        let mut fake = Fake { reads: [snapshot(1, 25, false)].into(), accept: true, ..Default::default() };
        let report = super::execute(&mut fake, &job, || true);
        assert!(fake.selections.is_empty());
        s.complete_fast(report);
        assert_eq!(s.cached().controls.qam_output_outcome(&key), Some(QamOutputOutcome::Unconfirmed));
    }
}

#[cfg(test)]
mod w32_radio_observation_tests {
    use super::*;
    use super::super::telemetry::{Bluetooth, Charge, WifiDetails};

    fn radios(wifi: RadioState, bluetooth: RadioState) -> Radios {
        Radios { wifi, bluetooth, airplane_mode: RadioState::Off, ssh_active: false }
    }

    fn linked(signal: u8) -> Health {
        Health {
            battery: Battery::Absent,
            wifi: Wifi::Connected,
            wifi_details: WifiDetails {
                ssid: Some("synthetic-ap".into()),
                signal: Some(signal),
                ..WifiDetails::default()
            },
            bluetooth: Bluetooth {
                power: BluetoothPower::On,
                connected_devices: vec!["synthetic-pad".into()],
            },
        }
    }

    fn receive(
        state: &mut State, at: Instant, rad: Option<Radios>, health: Option<Health>,
        request: Option<RadioRequest>,
    ) {
        state.queued.radio = request;
        state.queued.read_radios = rad.is_some() && request.is_none();
        state.queued.read_sysfs = health.is_some();
        let (job, _, _) = state.next_slow();
        let mut report = Report {
            network_generation: job.network_generation,
            radio_sampled_at: rad.is_some().then_some(at),
            health_sampled_at: health.is_some().then_some(at),
            radios: rad,
            health: health.unwrap_or_default(),
            ..Report::default()
        };
        state.active = Job::default();
        state.merge_network(&job, &mut report, at);
    }

    #[test]
    fn w34_battery_expires_on_observation_time_despite_late_delivery_and_fresh_radios() {
        let start = Instant::now();
        let completed = start + Duration::from_secs(10);
        let expires = start + NETWORK_OBSERVATION_VALID;
        let mut state = State::default();
        let charging = Health {
            battery: Battery::Present {
                percent: Some(62),
                charge: Charge::Charging,
                details: Default::default(),
            },
            ..linked(75)
        };

        // A cached value without a real Health stamp is not a battery readback.
        state.report.health = charging.clone();
        assert_eq!(state.cached_at(start).health.battery, Battery::Unknown);

        state.queued.read_sysfs = true;
        let (job, _, _) = state.next_slow();
        let mut report = Report {
            network_generation: job.network_generation,
            health: charging,
            health_sampled_at: Some(start),
            ..Report::default()
        };
        state.active = Job::default();
        state.merge_network(&job, &mut report, completed);
        receive(
            &mut state, expires - Duration::from_secs(1),
            Some(radios(RadioState::On, RadioState::On)), None, None,
        );
        let current = state.cached_at(expires - Duration::from_millis(1));
        assert_eq!(current.battery_percent, Some(62));
        assert!(current.battery_charging);

        // Keep a slow refresh in flight across the existing TTL. It does not
        // authorize publishing the previous pack or prevent a known RF state.
        state.active.read_sysfs = true;
        let expired = state.cached_at(expires);
        assert_eq!(expired.health.battery, Battery::Unknown);
        assert_eq!(expired.battery_percent, None);
        assert!(!expired.battery_charging && !expired.battery_alert());
        assert_eq!(expired.on_ac_power(), None);
        assert_eq!(expired.charging_eta_secs(None), None);
        assert_eq!(expired.header_bluetooth_readback(), (true, false));
    }

    #[test]
    fn w34_battery_failed_sample_clears_old_alert_and_fresh_samples_restore_it() {
        let start = Instant::now();
        let failed = start + Duration::from_secs(1);
        let restored = failed + Duration::from_secs(1);
        let expires = restored + NETWORK_OBSERVATION_VALID;
        let mut state = State::default();
        let low = Health {
            battery: Battery::Present {
                percent: Some(4),
                charge: Charge::Discharging,
                details: Default::default(),
            },
            ..linked(63)
        };
        receive(&mut state, start, None, Some(low.clone()), None);
        assert!(state.cached_at(start).battery_alert());

        receive(
            &mut state, failed, None,
            Some(Health { battery: Battery::Unknown, ..linked(57) }), None,
        );
        let unknown = state.cached_at(failed);
        assert_eq!(unknown.battery_percent, None);
        assert!(!unknown.battery_charging && !unknown.battery_alert());
        assert_eq!(unknown.header_wifi_readback(), (Some(57), false));

        receive(&mut state, restored, None, Some(low), None);
        let current = state.cached_at(expires - Duration::from_millis(1));
        assert_eq!(current.battery_percent, Some(4));
        assert!(current.battery_alert() && current.battery_discharging());
        let expired = state.cached_at(expires);
        assert_eq!(expired.health.battery, Battery::Unknown);
        assert!(!expired.battery_alert() && !expired.battery_discharging());
    }

    #[test]
    fn w34_radio_pending_and_audio_loading_keep_unrelated_readbacks() {
        use super::super::net_diag::HttpProxyState;

        let now = Instant::now();
        let mut state = State::default();
        let both_on = radios(RadioState::On, RadioState::On);
        receive(&mut state, now, Some(both_on), Some(linked(75)), None);
        let detail = WifiConnectionDetail {
            ssid: "synthetic-ap".into(),
            ..Default::default()
        };
        state.report.wifi = Some(WifiSnapshot {
            detail: Some(detail.clone()),
            scoped_details: Some((
                WifiNetworkDetails { detail, proxy: HttpProxyState::Automatic },
                now,
            )),
            saved: vec![SavedWifiNetwork {
                name: "synthetic-ap".into(),
                uuid: "fixture-only".into(),
                active: true,
            }],
            ..Default::default()
        });
        state.queued.read_audio = true;
        let audio_only = state.cached_at(now);
        assert!(audio_only.controls.loading);
        assert_eq!(audio_only.header_wifi_readback(), (Some(75), false));
        assert_eq!(audio_only.header_bluetooth_readback(), (true, true));
        assert!(audio_only.header_radio_notice().is_none());

        state.queued.radio = Some(RadioRequest::Bluetooth(false));
        let bt_pending = state.cached_at(now);
        assert!(bt_pending.controls.pending_radio); // global writes remain interlocked
        assert!(!bt_pending.controls.wifi_read_pending());
        assert!(bt_pending.controls.bluetooth_read_pending());
        assert_eq!(bt_pending.header_wifi_readback(), (Some(75), false));
        assert!(bt_pending.controls.wifi_detail.is_some());
        assert!(bt_pending.controls.wifi_network_details().is_some());
        assert!(bt_pending.controls.saved_wifi[0].active);
        assert_eq!(bt_pending.effective_bluetooth_power(), BluetoothPower::Unknown);
        assert_eq!(bt_pending.header_bluetooth_readback(), (false, false));
        assert!(!bt_pending.bluetooth_detail().contains("synthetic-pad"));

        state.queued.radio = None;
        state.active.radio = Some(RadioRequest::Wifi(false));
        let wifi_pending = state.cached_at(now);
        assert!(wifi_pending.controls.pending_radio);
        assert!(wifi_pending.controls.wifi_read_pending());
        assert!(!wifi_pending.controls.bluetooth_read_pending());
        assert_eq!(wifi_pending.header_wifi_readback(), (None, false));
        assert!(wifi_pending.controls.wifi_detail.is_none());
        assert!(wifi_pending.controls.wifi_network_details().is_none());
        assert!(!wifi_pending.controls.saved_wifi[0].active);
        assert_eq!(wifi_pending.header_bluetooth_readback(), (true, true));
        assert!(wifi_pending.bluetooth_detail().contains("synthetic-pad"));
    }

    #[test]
    fn w34_radio_airplane_masks_both_but_wifi_connection_work_masks_only_wifi() {
        let now = Instant::now();
        let mut state = State::default();
        receive(
            &mut state, now, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None,
        );
        state.active.wifi = Some(WifiRequest::DisconnectActive);
        let wifi_busy = state.cached_at(now);
        assert!(!wifi_busy.controls.pending_radio && wifi_busy.controls.wifi_read_pending());
        assert_eq!(wifi_busy.header_wifi_readback(), (None, false));
        assert_eq!(wifi_busy.header_bluetooth_readback(), (true, true));
        state.active.wifi = None;

        for enabled in [true, false] {
            state.active.radio = Some(RadioRequest::Airplane(enabled));
            let airplane = state.cached_at(now);
            assert!(airplane.controls.pending_radio && airplane.controls.wifi_read_pending());
            assert!(airplane.controls.bluetooth_read_pending());
            assert_eq!(airplane.header_wifi_readback(), (None, false));
            assert_eq!(airplane.header_bluetooth_readback(), (false, false));
        }
    }

    #[test]
    fn w43_wifi_discovery_keeps_fresh_link_and_mutation_retires_it_until_post_action_read() {
        let now = Instant::now();
        let mut state = State::default();
        receive(&mut state, now, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None);
        let at = now + Duration::from_secs(1);
        // Both automatic first-page discovery and explicit rescan use this request.
        state.queued.wifi = Some(WifiRequest::Scan);
        for active in [false, true] {
            if active { state.next_slow(); }
            let visible = state.cached_at(at);
            assert!(visible.controls.wifi_busy);
            assert!(!visible.controls.wifi_read_pending());
            assert_eq!(visible.controls.wifi_toggle_target(), None); // Still interlocked.
            assert_eq!(visible.header_wifi_readback(), (Some(75), false));
            assert!(visible.header_radio_notice().is_none());
            assert!(visible.wifi_detail().contains("synthetic-ap"));
        }
        let expired = state.cached_at(now + NETWORK_OBSERVATION_VALID);
        assert_eq!(expired.header_wifi_readback(), (None, false));
        assert!(!expired.wifi_detail().contains("synthetic-ap"));
        assert!(expired.header_radio_notice().is_none());

        // Expired discovery is not a mutation failure or a radio fault.
        let scan = state.active.clone();
        state.active = Job::default();
        state.complete_job(scan, Report { radio_error: RadioError::Unconfirmed, ..Report::default() }, None);
        assert_eq!(state.cached_at(at).controls.radio_error, RadioError::None);
        assert!(state.cached_at(at).header_radio_notice().is_none());

        // No association mutation may publish old identity or signal, even
        // through raw Health fields or a previous receipt. A timeout does not
        // release the pre-action observation back into the UI.
        state.active = Job::default();
        state.queued.wifi = Some(WifiRequest::DisconnectActive);
        state.report.wifi_status = Some("old synthetic-ap".into());
        let pending = state.cached_at(at);
        assert!(pending.controls.wifi_read_pending());
        assert!(pending.health.wifi_details.ssid.is_none());
        assert!(pending.health.wifi_details.signal.is_none());
        assert!(pending.controls.wifi_status.is_none());
        assert_eq!(pending.header_radio_notice().as_deref(), Some(i18n::t!("Wi-Fi operation pending")));
        let (job, _, _) = state.next_slow();
        state.active = Job::default();
        state.complete_job(job.clone(), Report {
            network_generation: job.network_generation,
            radio_error: RadioError::Unconfirmed,
            wifi_status: Some("Wireless change not confirmed.".into()),
            ..Report::default()
        }, None);
        let failed = state.cached_at(at);
        assert!(!failed.controls.wifi_read_pending());
        assert_eq!(failed.controls.radio_error, RadioError::Unconfirmed);
        assert_eq!(failed.header_wifi_readback(), (None, false));
        assert!(!failed.wifi_detail().contains("synthetic-ap"));
        assert!(state.network_recheck_at.is_some());
        // Real subsequent read, not the write receipt, restores link evidence.
        let refreshed = Instant::now() + Duration::from_secs(2);
        receive(&mut state, refreshed, None, Some(linked(42)), None);
        assert_eq!(state.cached_at(refreshed).header_wifi_readback(), (Some(42), false));
    }

    #[test]
    fn w43_wifi_cold_and_periodic_reads_do_not_claim_a_user_operation() {
        let now = Instant::now();
        let mut state = State::default();
        state.queue_sysfs_snapshot(false, now);
        state.queue_radio_snapshot(false, now);
        state.queued.read_wifi = true;
        let (read, _, _) = state.next_slow();
        assert!(read.read_sysfs && read.read_radios && read.read_wifi && read.passive_read());
        let cold = state.cached_at(now);
        assert!(!cold.controls.wifi_busy && !cold.controls.wifi_read_pending());
        assert_eq!(cold.header_wifi_readback(), (None, false));
        assert_ne!(cold.header_radio_notice().as_deref(), Some(i18n::t!("Wi-Fi operation pending")));
        receive(&mut state, now, Some(radios(RadioState::On, RadioState::On)), Some(linked(57)), None);
        state.queued.read_wifi = true;
        state.next_slow();
        let fresh = state.cached_at(now + Duration::from_secs(1));
        assert_eq!(fresh.header_wifi_readback(), (Some(57), false));
        assert!(fresh.header_radio_notice().is_none());
        assert!(!fresh.controls.wifi_read_pending());
        let expired = state.cached_at(now + NETWORK_OBSERVATION_VALID);
        assert_eq!(expired.header_wifi_readback(), (None, false));
        assert_ne!(expired.header_radio_notice().as_deref(), Some(i18n::t!("Wi-Fi operation pending")));
    }

    #[test]
    fn w34_radio_pending_completion_respects_cutover_and_observation_expiry() {
        let start = Instant::now();
        let mut state = State::default();
        let both_on = radios(RadioState::On, RadioState::On);
        receive(&mut state, start, Some(both_on), Some(linked(75)), None);
        state.active.radio = Some(RadioRequest::Wifi(true));
        assert_eq!(state.cached_at(start).header_wifi_readback(), (None, false));
        assert_eq!(state.cached_at(start).header_bluetooth_readback(), (true, true));

        let readback = start + Duration::from_secs(1);
        receive(&mut state, readback, Some(both_on), None, Some(RadioRequest::Wifi(true)));
        let without_association = state.cached_at(readback);
        assert!(!without_association.controls.pending_radio);
        assert_eq!(without_association.header_wifi_readback(), (None, false));
        assert_eq!(without_association.header_bluetooth_readback(), (true, true));

        let refreshed = readback + Duration::from_secs(1);
        receive(&mut state, refreshed, None, Some(linked(42)), None);
        assert_eq!(state.cached_at(refreshed).header_wifi_readback(), (Some(42), false));

        let expired = refreshed + NETWORK_OBSERVATION_VALID;
        state.queued.radio = Some(RadioRequest::Bluetooth(false));
        assert_eq!(state.cached_at(expired).header_wifi_readback(), (None, false));
        state.queued.radio = None; // No readback arrived: the old device cannot reappear.
        let timed_out = state.cached_at(expired);
        assert_eq!(timed_out.header_wifi_readback(), (None, false));
        assert_eq!(timed_out.header_bluetooth_readback(), (false, false));
        assert_eq!(timed_out.effective_bluetooth_power(), BluetoothPower::Unknown);
    }

    #[test]
    fn w32_radio_wifi_off_then_on_retires_association_until_a_new_health_read() {
        let start = Instant::now();
        let mut state = State::default();
        let both_on = radios(RadioState::On, RadioState::On);
        receive(&mut state, start, Some(both_on), Some(linked(75)), None);
        state.report.wifi = Some(WifiSnapshot {
            detail: Some(WifiConnectionDetail { ssid: "synthetic-ap".into(), ..Default::default() }),
            saved: vec![SavedWifiNetwork { name: "fixture".into(), uuid: "fixture-id".into(), active: true }],
            ..Default::default()
        });
        assert_eq!(state.cached_at(start).header_wifi_readback(), (Some(75), false));

        let off_at = start + Duration::from_secs(1);
        receive(&mut state, off_at, Some(radios(RadioState::Off, RadioState::On)), None,
            Some(RadioRequest::Wifi(false)));
        let off = state.cached_at(off_at);
        assert_eq!(off.controls.radios.wifi, RadioState::Off);
        assert_eq!(off.header_wifi_readback(), (None, true));
        assert!(off.controls.wifi_detail.is_none() && !off.controls.saved_wifi[0].active);
        assert!(state.report.wifi.as_ref().unwrap().detail.is_none());

        let on_at = start + Duration::from_secs(2);
        receive(&mut state, on_at, Some(both_on), None, Some(RadioRequest::Wifi(true)));
        let on = state.cached_at(on_at);
        assert_eq!(on.controls.radios.wifi, RadioState::On);
        assert_eq!(on.health.wifi, Wifi::Unknown);
        assert_eq!(on.header_wifi_readback(), (None, false));
        assert!(on.health.wifi_details.ssid.is_none() && on.controls.wifi_detail.is_none());

        let confirmed = start + Duration::from_secs(3);
        receive(&mut state, confirmed, None, Some(linked(42)), None);
        assert_eq!(state.cached_at(confirmed).header_wifi_readback(), (Some(42), false));
        assert!(state.queued.read_wifi && state.queued.wifi.is_none());
    }

    #[test]
    fn w32_radio_same_cycle_negative_masks_conflicting_health_on_both_links() {
        let now = Instant::now();
        let mut state = State::default();
        let blocked = radios(RadioState::Off, RadioState::Unavailable);
        receive(&mut state, now, Some(blocked), Some(linked(75)), None);
        let visible = state.cached_at(now);
        assert_eq!(visible.health.wifi, Wifi::Blocked);
        assert_eq!(visible.header_wifi_readback(), (None, true));
        assert_eq!(visible.effective_bluetooth_power(), BluetoothPower::Unavailable);
        assert!(visible.health.bluetooth.connected_devices.is_empty());
        assert_eq!(visible.battery_percent, None);
    }

    #[test]
    fn w32_radio_expiring_cutoff_cannot_reveal_rejected_same_cycle_detail() {
        let at = Instant::now();
        let health_at = at + Duration::from_millis(300);
        let mut state = State::default();
        let job = Job { read_radios: true, read_sysfs: true, network_generation: 1, ..Job::default() };
        let mut report = Report {
            radios: Some(radios(RadioState::Off, RadioState::Off)),
            health: linked(75), network_generation: 1, radio_sampled_at: Some(at),
            health_sampled_at: Some(health_at), ..Report::default()
        };
        state.merge_network(&job, &mut report, health_at);
        assert_eq!(state.cached_at(health_at).header_wifi_readback(), (None, true));
        let expires_first = at + NETWORK_OBSERVATION_VALID;
        let projected = state.cached_at(expires_first);
        assert_eq!(projected.header_wifi_readback(), (None, false));
        assert_eq!(projected.header_bluetooth_readback(), (false, false));
        assert!(projected.health.bluetooth.connected_devices.is_empty());
    }

    #[test]
    fn w32_radio_newer_health_wins_without_a_late_radio_undo() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let mut state = State::default();
        receive(&mut state, now, Some(radios(RadioState::Off, RadioState::Off)), None, None);
        let old = state.radio_observation.unwrap();
        receive(&mut state, later, None, Some(linked(61)), None);
        let mut delayed = Report { network_generation: old.generation, radio_sampled_at: Some(old.at),
            radios: Some(radios(RadioState::Off, RadioState::Off)), ..Report::default() };
        state.merge_network(&Job { network_generation: old.generation, read_radios: true, ..Job::default() },
            &mut delayed, later);
        let current = state.cached_at(later);
        assert_eq!(current.header_wifi_readback(), (Some(61), false));
        assert_eq!(current.controls.radios.wifi, RadioState::On);
        assert_eq!(current.header_bluetooth_readback(), (true, true));
        assert_eq!(current.bluetooth_toggle_target(), Some(false));
    }

    #[test]
    fn w32_radio_bluetooth_reenable_reports_power_without_old_device() {
        let now = Instant::now();
        let mut state = State::default();
        receive(&mut state, now, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None);
        let off = now + Duration::from_secs(1);
        receive(&mut state, off, Some(radios(RadioState::On, RadioState::Off)), None,
            Some(RadioRequest::Bluetooth(false)));
        assert_eq!(state.cached_at(off).header_bluetooth_readback(), (false, false));
        assert_eq!(state.cached_at(off).header_wifi_readback(), (Some(75), false));

        let on = now + Duration::from_secs(2);
        receive(&mut state, on, Some(radios(RadioState::On, RadioState::On)), None,
            Some(RadioRequest::Bluetooth(true)));
        let fresh = state.cached_at(on);
        assert_eq!(fresh.header_bluetooth_readback(), (true, false));
        assert!(fresh.health.bluetooth.connected_devices.is_empty());
        assert_eq!(fresh.bluetooth_toggle_target(), Some(false));
    }

    #[test]
    fn w32_radio_new_unknown_does_not_pretend_online_or_disconnected() {
        let now = Instant::now();
        let lost = now + Duration::from_secs(1);
        let mut state = State::default();
        receive(&mut state, now, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None);
        receive(&mut state, lost, Some(Radios::default()), None, None);
        let current = state.cached_at(lost);
        assert_eq!(current.health.wifi, Wifi::Unknown);
        assert_eq!(current.header_wifi_readback(), (None, false));
        assert_eq!(current.header_bluetooth_readback(), (false, false));
        assert!(current.bluetooth_toggle_target().is_none());
    }

    #[test]
    fn w32_radio_15s_expiry_and_retry_are_read_only_and_coalesced() {
        let now = Instant::now();
        let expired = now + NETWORK_OBSERVATION_VALID;
        let mut state = State::default();
        receive(&mut state, now, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None);
        assert_eq!(state.cached_at(now + WIFI_LINK_VALID - Duration::from_millis(1)).header_wifi_readback(), (Some(75), false));
        assert_eq!(state.cached_at(now + WIFI_LINK_VALID).header_wifi_readback(), (None, false));
        assert_eq!(state.cached_at(expired - Duration::from_millis(1)).header_bluetooth_readback(), (true, true));
        assert_eq!(state.cached_at(expired).header_wifi_readback(), (None, false));
        assert_eq!(state.cached_at(expired).header_bluetooth_readback(), (false, false));
        state.queue_sysfs_snapshot(false, expired);
        state.queue_radio_snapshot(false, expired);
        let (read, _, _) = state.next_slow();
        assert!(read.read_sysfs && read.read_radios && read.passive_read());
        for _ in 0..20 {
            state.queue_sysfs_snapshot(false, expired);
            state.queue_radio_snapshot(false, expired);
        }
        assert!(!state.queued.read_sysfs && !state.queued.read_radios);
        receive(&mut state, expired, Some(Radios::default()), Some(Health::default()), None);
        let retry = expired + NETWORK_RECHECK_DELAY;
        state.queue_sysfs_snapshot(false, retry);
        assert!(state.queued.read_sysfs);
        receive(&mut state, retry, None, Some(Health::default()), None);
        state.queue_sysfs_snapshot(false, retry + NETWORK_RECHECK_DELAY);
        assert!(!state.queued.read_sysfs);
        assert!(state.queued.radio.is_none() && state.queued.wifi.is_none());
    }

    #[test]
    fn w50_power_live_independent_early_refresh_while_slow_read_stalled() {
        let start = Instant::now();
        let mut state = State { health_live_enabled: true, wifi_live_enabled: true, ..Default::default() };
        state.queued.read_sysfs = true;
        let (slow, _, _) = state.next_slow();
        assert!(slow.read_sysfs && slow.independent_health);
        state.queue_health_live(start);
        let power = state.next_health_live(LiveHealthKind::Battery, start);
        let bt = state.next_health_live(LiveHealthKind::Bluetooth, start);
        let battery = Battery::Present { percent: Some(62), charge: Charge::Charging, details: Default::default() };
        state.complete_health_live(LiveHealthKind::Battery, power, LiveHealthSample::Battery(battery), start);
        // A deliberately uncompleted Bluetooth ticket does not stop battery.
        let early = start + LIVE_HEALTH_RECHECK;
        for _ in 0..20 { state.queue_health_live(early); }
        assert!(state.has_health_live_work(LiveHealthKind::Battery));
        assert!(!state.has_health_live_work(LiveHealthKind::Bluetooth));
        let refresh = state.next_health_live(LiveHealthKind::Battery, early);
        for _ in 0..20 { state.queue_health_live(early); }
        assert!(!state.has_health_live_work(LiveHealthKind::Battery));
        let expiry = start + NETWORK_OBSERVATION_VALID;
        assert_eq!(state.cached_at(expiry - Duration::from_millis(1)).battery_percent, Some(62));
        assert_eq!(state.cached_at(expiry).battery_percent, None);
        state.complete_health_live(LiveHealthKind::Battery, refresh, LiveHealthSample::Battery(battery), expiry);
        state.complete_health_live(LiveHealthKind::Bluetooth, bt,
            LiveHealthSample::Bluetooth(linked(80).bluetooth), expiry);
        assert_eq!(state.cached_at(expiry).battery_percent, None);
        assert_eq!(state.cached_at(expiry).header_bluetooth_readback(), (false, false));
        let recover = state.battery_live.deadline().unwrap();
        assert!(recover > expiry);
        state.queue_health_live(recover);
        let fresh = state.next_health_live(LiveHealthKind::Battery, recover);
        state.complete_health_live(LiveHealthKind::Battery, fresh, LiveHealthSample::Battery(battery), recover);
        assert_eq!(state.cached_at(recover).battery_percent, Some(62));
        assert!(state.cached_at(recover).battery_charging);
        assert_eq!(state.cached_at(recover).header_wifi_readback(), (None, false));
        assert_eq!(state.battery_observation.unwrap().at, recover);
        assert!(state.active.read_sysfs);
    }

    #[test]
    fn w50_bluetooth_live_newer_read_does_not_renew_battery_or_wifi() {
        let start = Instant::now();
        let mut state = State::default();
        let battery = Battery::Present { percent: Some(42), charge: Charge::Charging, details: Default::default() };
        receive(&mut state, start, Some(radios(RadioState::On, RadioState::On)),
            Some(Health { battery, ..linked(75) }), None);
        state.health_live_enabled = true;
        let later = start + LIVE_HEALTH_RECHECK;
        state.queue_health_live(later);
        let bt = state.next_health_live(LiveHealthKind::Bluetooth, later);
        state.complete_health_live(LiveHealthKind::Bluetooth, bt,
            LiveHealthSample::Bluetooth(linked(75).bluetooth), later);
        let expiry = start + NETWORK_OBSERVATION_VALID;
        assert_eq!(state.cached_at(expiry).header_bluetooth_readback(), (true, true));
        assert_eq!(state.cached_at(expiry).battery_percent, None);
        assert_eq!(state.cached_at(expiry).header_wifi_readback(), (None, false));
        assert_eq!(state.cached_at(later + NETWORK_OBSERVATION_VALID).header_bluetooth_readback(), (false, false));
    }

    #[test]
    fn w50_power_live_resume_and_bt_revocation_never_republish_an_old_ticket() {
        let start = Instant::now();
        let monitor = SystemMonitor::default();
        let mut state = monitor.shared.0.lock().unwrap();
        state.health_live_enabled = true;
        state.queue_health_live(start);
        let old_power = state.next_health_live(LiveHealthKind::Battery, start);
        let old_bt = state.next_health_live(LiveHealthKind::Bluetooth, start);
        let pack = Battery::Present { percent: Some(54), charge: Charge::Discharging, details: Default::default() };
        drop(state);
        monitor.invalidate_status();
        let after = start + Duration::from_secs(1);
        let mut state = monitor.shared.0.lock().unwrap();
        state.complete_health_live(LiveHealthKind::Battery, old_power, LiveHealthSample::Battery(pack), after);
        state.complete_health_live(LiveHealthKind::Bluetooth, old_bt, LiveHealthSample::Bluetooth(linked(80).bluetooth), after);
        assert_eq!(state.cached_at(after).battery_percent, None);
        assert_eq!(state.cached_at(after).header_bluetooth_readback(), (false, false));
        state.queue_health_live(after);
        let power = state.next_health_live(LiveHealthKind::Battery, after);
        let bt = state.next_health_live(LiveHealthKind::Bluetooth, after);
        state.queued.radio = Some(RadioRequest::Bluetooth(false));
        assert!(!state.health_live_current(LiveHealthKind::Bluetooth, bt));
        assert!(state.health_live_current(LiveHealthKind::Battery, power));
        state.complete_health_live(LiveHealthKind::Battery, power, LiveHealthSample::Battery(pack), after);
        state.complete_health_live(LiveHealthKind::Bluetooth, bt, LiveHealthSample::Bluetooth(linked(80).bluetooth), after);
        assert_eq!(state.cached_at(after).battery_percent, Some(54));
        assert_eq!(state.cached_at(after).header_bluetooth_readback(), (false, false));
        assert_eq!(state.battery_live.deadline(), Some(after + LIVE_HEALTH_RETRY));
    }

    // All probes in this fixture are closure-provided synthetic data; no
    // process, network, sysfs read or real timer. The actual scheduler and
    // actual read_live_wifi provider determine the command count.
    fn saver_spy_link(state: &mut State, now: Instant, connected:bool, nmcli:&mut usize) -> NetworkObservation {
        let ticket=state.next_wifi_live(now);
        let (wifi,details)=super::super::telemetry::read_live_wifi(|tool,args|{
            if tool=="/usr/bin/nmcli"{*nmcli+=1;}
            match args.last().copied() {
                Some("status") => Some(if connected{"wifi:connected"}else{"wifi:disconnected"}.into()),
                Some("no") if connected => Some("yes:synthetic-ap:67".into()),
                Some("TYPE,SOFT,HARD") => Some("wlan unblocked unblocked".into()),
                _=>panic!("unexpected read-only provider command"),
            }
        });
        state.complete_wifi_live(ticket,wifi,details,now);
        ticket
    }

    fn saver_spy_health(state:&mut State, now:Instant, pack:Battery, battery:&mut usize, bluetooth:&mut usize) {
        state.queue_health_live(now);
        if state.has_health_live_work(LiveHealthKind::Battery) {
            let ticket=state.next_health_live(LiveHealthKind::Battery,now);
            *battery+=1;
            state.complete_health_live(LiveHealthKind::Battery,ticket,LiveHealthSample::Battery(pack),now);
        }
        if state.has_health_live_work(LiveHealthKind::Bluetooth) {
            let ticket=state.next_health_live(LiveHealthKind::Bluetooth,now);
            *bluetooth+=1;
            state.complete_health_live(LiveHealthKind::Bluetooth,ticket,
                LiveHealthSample::Bluetooth(linked(67).bluetooth),now);
        }
    }

    #[test]
    fn w52_saver_sixty_seconds_omit_only_periodic_wifi_reads_with_independent_power() {
        let start=Instant::now()+Duration::from_secs(2);
        let pack=Battery::Present{percent:Some(62),charge:Charge::Charging,details:Default::default()};
        let run=|demand| {
            let mut state=State{health_live_enabled:true,wifi_live_enabled:true,..Default::default()};
            let (mut wifi_calls,mut battery_reads,mut bluetooth_reads)=(0,0,0);
            // A genuine previous visible observation; the covered minute is
            // measured separately. A fresh power/BT sample is not a link read.
            let before=start-Duration::from_secs(2);
            saver_spy_health(&mut state,before,pack,&mut battery_reads,&mut bluetooth_reads);
            state.queue_wifi_live(before);
            let old=saver_spy_link(&mut state,before,true,&mut wifi_calls);
            wifi_calls=0;battery_reads=0;bluetooth_reads=0;
            for second in 0..60 {
                let now=start+Duration::from_secs(second);
                saver_spy_health(&mut state,now,pack,&mut battery_reads,&mut bluetooth_reads);
                for _ in 0..4 {
                    assert_eq!(state.queue_snapshot_wifi(demand,now),demand);
                }
                if state.has_wifi_live_work() {saver_spy_link(&mut state,now,true,&mut wifi_calls);}
                if demand==SnapshotDemand::PaintedSaver {
                    assert!(state.snapshot_wifi_wakeup(demand,now).is_none());
                } else {
                    assert!(state.snapshot_wifi_wakeup(demand,now).is_some());
                }
                if demand==SnapshotDemand::PaintedSaver && second>=4 {
                    assert_eq!(state.wifi_observation,Some(old),"power and cached link clocks are independent");
                    assert_eq!(state.cached_at(now).header_wifi_readback(),(None,false));
                    assert!(!state.wifi_live_queued && state.wifi_live_active.is_none());
                    assert!(state.saver_link_cached);
                }
                assert_eq!(state.cached_at(now).battery_percent,Some(62));
                assert!(state.cached_at(now).battery_charging);
            }
            (wifi_calls,battery_reads,bluetooth_reads)
        };
        let full=run(SnapshotDemand::Visible);
        let saver=run(SnapshotDemand::PaintedSaver);
        assert_eq!(full,(60,6,6));
        assert_eq!(saver,(0,6,6));
    }

    #[test]
    fn w52_saver_link_cache_force_wake_low_power_pending_and_disconnect_keep_real_receipts() {
        let now=Instant::now();
        let healthy=Battery::Present{percent:Some(62),charge:Charge::Discharging,details:Default::default()};
        let low=Battery::Present{percent:Some(15),charge:Charge::Discharging,details:Default::default()};
        let mut state=State{health_live_enabled:true,wifi_live_enabled:true,..Default::default()};
        let (mut calls,mut power,mut bt)=(0,0,0);
        saver_spy_health(&mut state,now,healthy,&mut power,&mut bt);
        state.queue_wifi_live(now);
        let first=saver_spy_link(&mut state,now,true,&mut calls);
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,now),SnapshotDemand::PaintedSaver);
        assert_eq!(state.cached_at(now).header_wifi_readback(),(Some(67),false));
        let force=now+Duration::from_millis(500);
        // Explicit force is not suppressed by the saver-demand marker.
        state.queue_forced_wifi_live(force);
        state.queue_forced_wifi_live(force);
        assert!(state.has_wifi_live_work());
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,force),SnapshotDemand::PaintedSaver);
        let forced=state.next_wifi_live(force);
        assert_ne!(first,forced);
        let wake=force+Duration::from_millis(1);
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::Visible,wake),SnapshotDemand::Visible);
        assert!(!state.saver_link_cached && !state.has_wifi_live_work());
        assert!(state.wifi_live_current(forced),"never cancel an already owned explicit read");
        state.complete_wifi_live(forced,Wifi::Connected,linked(68).wifi_details,wake);
        // Waking before the old 2s cadence requests a single actual next read.
        state.queue_snapshot_wifi(SnapshotDemand::Visible,wake);
        state.queue_snapshot_wifi(SnapshotDemand::Visible,wake);
        assert!(state.has_wifi_live_work());
        let fresh=saver_spy_link(&mut state,wake,false,&mut calls);
        assert_eq!(state.cached_at(wake).health.wifi,Wifi::Disconnected);
        assert_eq!(state.cached_at(wake).header_wifi_readback(),(None,true));
        state.complete_wifi_live(forced,Wifi::Connected,linked(99).wifi_details,wake);
        assert_eq!(state.wifi_observation,Some(fresh));
        assert_eq!(state.cached_at(wake).health.wifi,Wifi::Disconnected);

        // An actual queued mutation, pending recheck, missing independent
        // reader, low pack or stale/unknown power must fall back to full.
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,wake),SnapshotDemand::PaintedSaver);
        state.queued.radio=Some(RadioRequest::Wifi(false));
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,wake),SnapshotDemand::Visible);
        assert!(state.queued.radio.is_some() && !state.has_wifi_live_work());
        state.queued.radio=None;
        state.network_recheck_at=Some(wake+NETWORK_RECHECK_DELAY);
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,wake),SnapshotDemand::Visible);
        state.network_recheck_at=None;
        let next=now+LIVE_HEALTH_RECHECK;
        saver_spy_health(&mut state,next,low,&mut power,&mut bt);
        assert!(state.cached_at(next).battery_alert());
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,next),SnapshotDemand::Visible);
        assert!(state.cached_at(next).battery_discharging());
        let stale=next+NETWORK_OBSERVATION_VALID;
        assert_eq!(state.cached_at(stale).battery_percent,None);
        assert_eq!(state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,stale),SnapshotDemand::Visible);
        let mut no_worker=State{wifi_live_enabled:true,..Default::default()};
        assert_eq!(no_worker.queue_snapshot_wifi(SnapshotDemand::PaintedSaver,now),SnapshotDemand::Visible);
        assert!(no_worker.has_wifi_live_work());
    }

    #[test]
    fn w50_wifi_early_single_flight_does_not_renew_other_health_or_accept_late_samples() {
        let start = Instant::now();
        let mut state = State { wifi_live_enabled: true, ..Default::default() };
        receive(&mut state, start, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None);
        state.queue_wifi_live(start);
        let initial = state.next_wifi_live(start);
        let retry = start + WIFI_LINK_RECHECK;
        for _ in 0..20 { state.queue_wifi_live(retry); }
        assert!(!state.wifi_live_queued);
        state.complete_wifi_live(initial, Wifi::Connected, linked(80).wifi_details, start);
        state.queue_wifi_live(retry);
        let pending = state.next_wifi_live(retry);
        let expires = start + WIFI_LINK_VALID;
        assert_eq!(state.cached_at(expires - Duration::from_millis(1)).header_wifi_readback(), (Some(80), false));
        assert_eq!(state.cached_at(expires).header_wifi_readback(), (None, false));
        assert_eq!(state.cached_at(expires).header_bluetooth_readback(), (true, true));
        assert!(state.cached_at(expires).header_radio_notice().is_none());
        state.complete_wifi_live(pending, Wifi::Unknown, Default::default(), expires);
        assert_eq!(state.cached_at(expires).header_wifi_readback(), (None, false));
        state.queue_wifi_live(expires);
        let recovered = state.next_wifi_live(expires);
        state.complete_wifi_live(recovered, Wifi::Connected, linked(44).wifi_details, expires);
        assert_eq!(state.cached_at(expires).header_wifi_readback(), (Some(44), false));
        state.complete_wifi_live(pending, Wifi::Connected, linked(99).wifi_details, expires);
        assert_eq!(state.cached_at(expires).header_wifi_readback(), (Some(44), false));
        assert_eq!(state.health_observation.unwrap().at, start);
        assert_eq!(state.radio_observation.unwrap().at, start);
        assert_eq!(state.cached_at(start + NETWORK_OBSERVATION_VALID).header_bluetooth_readback(), (false, false));
    }

    #[test]
    fn w50_wifi_failed_early_refresh_keeps_only_original_lease_and_late_health_cannot_replace() {
        let start = Instant::now();
        let mut state = State { wifi_live_enabled: true, ..Default::default() };
        state.queued.read_sysfs = true;
        let (slow, _, _) = state.next_slow();
        state.queue_wifi_live(start);
        let first = state.next_wifi_live(start);
        state.complete_wifi_live(first, Wifi::Connected, linked(70).wifi_details, start);
        let retry = start + WIFI_LINK_RECHECK;
        state.queue_wifi_live(retry);
        let second = state.next_wifi_live(retry);
        state.complete_wifi_live(second, Wifi::Unknown, Default::default(), retry);
        assert_eq!(state.cached_at(retry).header_wifi_readback(), (Some(70), false));
        assert_eq!(state.wifi_observation.unwrap().at, start);
        let mut older = Report {
            network_generation: slow.network_generation, health_sampled_at: Some(retry),
            health: linked(99), ..Report::default()
        };
        state.active = Job::default();
        state.merge_network(&slow, &mut older, retry);
        assert_eq!(state.cached_at(retry).header_wifi_readback(), (Some(70), false));
        assert_eq!(state.cached_at(start + WIFI_LINK_VALID).header_wifi_readback(), (None, false));
        assert_eq!(state.cached_at(retry).header_bluetooth_readback(), (true, true));
    }

    #[test]
    fn w50_wifi_publication_clock_and_crossed_retry_boundary_remain_live() {
        let scheduled = Instant::now();
        let sample = scheduled + Duration::from_millis(5);
        let mut state = State { wifi_live_enabled: true, ..Default::default() };
        assert_eq!(state.wifi_live_wakeup(scheduled), Some(Duration::ZERO));
        state.queue_wifi_live(scheduled);
        assert_eq!(state.wifi_live_wakeup(scheduled), None);
        let ticket = state.next_wifi_live(sample);
        assert_eq!(state.wifi_live_wakeup(sample), None);
        state.complete_wifi_live(ticket, Wifi::Connected, linked(64).wifi_details, sample);
        // A worker that completed after the initial queue pass has real
        // evidence only against the later publication clock.
        assert_eq!(state.cached_at(scheduled).header_wifi_readback(), (None, false));
        assert_eq!(state.cached_at(sample).header_wifi_readback(), (Some(64), false));
        let due = sample + WIFI_LINK_RECHECK;
        let before = due - Duration::from_millis(1);
        assert_eq!(state.wifi_live_wakeup(before), Some(Duration::from_millis(1)));
        state.queue_wifi_live(before);
        assert!(!state.wifi_live_queued);
        // The second lock can be acquired after that deadline. Return an
        // immediate repaint, not None or a far-away battery/clock deadline.
        assert_eq!(state.wifi_live_wakeup(due), Some(Duration::ZERO));
        assert_eq!(state.wifi_live_wakeup(due + Duration::from_millis(1)), Some(Duration::ZERO));
        state.queue_wifi_live(due);
        assert!(state.wifi_live_queued);
        assert_eq!(state.wifi_live_wakeup(due), None);
        let next = state.next_wifi_live(due);
        assert_eq!(state.wifi_live_wakeup(due), None);
        // A failed refresh cannot renew the earlier lease or invent signal.
        state.complete_wifi_live(next, Wifi::Unknown, Default::default(), due);
        assert_eq!(state.cached_at(sample + WIFI_LINK_VALID).header_wifi_readback(), (None, false));
        state.queued.radio = Some(RadioRequest::Wifi(false));
        assert_eq!(state.wifi_live_wakeup(due + WIFI_LINK_RECHECK), None);
    }

    #[test]
    fn w50_wifi_mutation_and_cutover_reject_inflight_refresh() {
        let start = Instant::now();
        let mut state = State { wifi_live_enabled: true, ..Default::default() };
        receive(&mut state, start, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None);
        state.queue_wifi_live(start);
        let pending = state.next_wifi_live(start);
        state.queued.radio = Some(RadioRequest::Wifi(false));
        assert!(!state.wifi_live_current(pending));
        state.complete_wifi_live(pending, Wifi::Connected, linked(99).wifi_details, start);
        assert_eq!(state.cached_at(start).header_wifi_readback(), (None, false));
        state.queued.radio = None;
        receive(&mut state, start + Duration::from_secs(1),
            Some(radios(RadioState::Off, RadioState::On)), None, Some(RadioRequest::Wifi(false)));
        assert_eq!(state.cached_at(start + Duration::from_secs(1)).header_wifi_readback(), (None, true));
        state.complete_wifi_live(pending, Wifi::Connected, linked(99).wifi_details, start);
        assert_eq!(state.cached_at(start + Duration::from_secs(1)).header_wifi_readback(), (None, true));
    }

    #[test]
    fn w32_radio_resume_retires_in_flight_sample_and_associations() {
        let now = Instant::now();
        let monitor = SystemMonitor::default();
        let before = {
            let mut state = monitor.shared.0.lock().unwrap();
            receive(&mut state, now, Some(radios(RadioState::On, RadioState::On)), Some(linked(75)), None);
            state.queued.read_sysfs = true;
            state.next_slow().0
        };
        monitor.invalidate_status();
        let mut state = monitor.shared.0.lock().unwrap();
        let mut stale = Report {
            network_generation: before.network_generation, health_sampled_at: Some(now),
            health: linked(99), ..Report::default()
        };
        state.queued.read_sysfs = true;
        let (fresh, _, _) = state.next_slow();
        state.merge_network(&fresh, &mut stale, now);
        let visible = state.cached_at(now);
        assert!(visible.controls.loading);
        assert_eq!(visible.health.wifi, Wifi::Unknown);
        assert_eq!(visible.header_wifi_readback(), (None, false));
        assert!(state.health_observation.is_none() && state.radio_observation.is_none());
    }
}


#[cfg(test)]
#[test]
fn w49_ethernet_publication_expires_and_failure_retires_it_independently() {
    let now = Instant::now();
    let mut state = State::default();
    let observed = EthernetReadback {
        status: super::net_diag::EthernetStatus::Connected,
        routes: None,
    };
    let job = |generation| Job { read_ethernet: true, network_generation: generation, ..Job::default() };
    let report = |generation, at, readback| Report {
        network_generation: generation,
        ethernet_readback: Some((readback, NetworkObservation { generation, at })),
        ..Report::default()
    };
    state.complete_job(job(1), report(1, now, Some(observed.clone())), None);
    assert_eq!(state.cached_at(now).controls.ethernet_readback(), Some(&observed));
    assert!(state.cached_at(now).controls.scoped_wifi_readback().is_none());
    assert!(state.cached_at(now + ETHERNET_VALID).controls.ethernet_readback().is_none());
    // A failed newer attempt removes the cache and a stale receipt can't revive it.
    state.complete_job(job(2), report(2, now + Duration::from_millis(1), None), None);
    state.complete_job(job(1), report(1, now, Some(observed)), None);
    assert!(state.cached_at(now + Duration::from_millis(2)).controls.ethernet_readback().is_none());
}

#[cfg(test)]
mod w41_scoped_wifi_publication_tests {
    use super::*;
    use super::super::net_diag::{HttpProxyState, WifiBroadcast, WifiIpv6Readback, WifiReachability};

    #[test]
    fn w53_wifi_details_visit_refresh_single_flight_and_remaining_throttle() {
        let ctx = egui::Context::default();
        let mut monitor = SystemMonitor::offline_test_monitor();
        let initial = Instant::now();
        let ms = Duration::from_millis(1);
        let old = super::super::net_diag::bracketed_wifi_dns_fixture("", "", 2).unwrap();
        monitor.seed_offline_network_details(Wifi::Connected, Some(old.clone()), None, initial, 1);
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, None, initial + ms, false),
            (false, false, WIFI_DETAIL_RECHECK - ms));
        // Equality at open orders a receipt as pre-visit, not fresh.
        let first = initial;
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(first), initial + ms, true),
            (true, false, WIFI_DETAIL_RECHECK));
        // Reopen while the old worker is in flight: do not queue a duplicate.
        let reopened = initial + ms * 10;
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), reopened, false),
            (true, false, WIFI_DETAIL_RECHECK));
        monitor.complete_queued_offline_wifi_details(initial + ms * 2, reopened + ms, Some(old));
        let snapshot = monitor.offline_cached_at(reopened + ms);
        assert!(snapshot.controls.scoped_wifi_readback().is_some());
        assert!(snapshot.controls.scoped_wifi_readback_after(reopened).is_none());
        // Its late delivery cannot make the old sample current for this page.
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), reopened + ms, true),
            (true, false, WIFI_DETAIL_RECHECK));
        let failed = reopened + ms * 2;
        monitor.complete_queued_offline_wifi_details(failed, failed, None);
        assert!(monitor.offline_cached_at(failed).controls.scoped_wifi_readback_after(reopened).is_none());
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), failed, false),
            (false, false, WIFI_DETAIL_RECHECK));
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), failed + ms * 1500, false),
            (false, false, WIFI_DETAIL_RECHECK - ms * 1500));
        // A normal separate health observation renews link freshness, not route
        // freshness. At the exact four-second boundary allow one retry.
        let due = failed + WIFI_DETAIL_RECHECK;
        {
            let mut state = monitor.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            state.wifi_observation = Some(NetworkObservation { generation: state.network_generation, at: due - ms });
        }
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), due - ms, false),
            (false, false, ms));
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), due, true),
            (true, false, WIFI_DETAIL_RECHECK));
        let current = super::super::net_diag::bracketed_wifi_dns_fixture("", "", 1).unwrap();
        monitor.complete_queued_offline_wifi_details(due + ms, due + ms, Some(current.clone()));
        let snapshot = monitor.offline_cached_at(due + ms);
        assert_eq!(snapshot.controls.scoped_wifi_readback_after(reopened), Some(&current));
        assert_eq!(monitor.offline_wifi_refresh_at(&ctx, Some(reopened), due + ms * 2, false),
            (false, false, WIFI_DETAIL_RECHECK - ms));
    }

    #[test]
    fn w52_m24r_passive_reconnect_failure_and_wake_reject_late_detail_groups() {
        let initial=Instant::now();
        let mut state=State::default();
        let job=|generation| Job {read_wifi:true,read_default_interfaces:true,
            read_ethernet:true,network_generation:generation,..Job::default()};
        let report=|generation,at,ip:&str,name:&str,ready:bool| {
            let stamp=NetworkObservation{generation,at};
            Report {
                network_generation:generation,wifi_read_finished:Some(at),
                wifi_route_details:ready.then(||(ScopedWifiReadback{
                    network:WifiNetworkDetails{detail:WifiConnectionDetail{
                        device:"wlan-fixture".into(),ip4_address:ip.into(),
                        gateway:"192.0.2.1".into(),dns:vec!["192.0.2.53".into()],..Default::default()
                    },proxy:HttpProxyState::Unknown},
                    ap:Some(WifiBroadcast{ssid:name.into(),signal:Some(50)}),
                    ipv6:WifiIpv6Readback{address:Some(("2001:db8::8".parse().unwrap(),64)),
                        gateway:Some("fe80::1".parse().unwrap())},
                    link_rate_kbps:Some(1000),reachability:WifiReachability::Portal,
                },stamp)),
                default_route_interfaces:Some(([DefaultRoute::Present("vpn-fixture".into()),DefaultRoute::Present("wlan-fixture".into())],stamp)),
                ethernet_readback:Some((Some(EthernetReadback {
                    status:super::super::net_diag::EthernetStatus::Connected,routes:None,
                }),stamp)),
                ..Report::default()
            }
        };
        state.report.health.wifi=Wifi::Connected;
        state.report.health.wifi_details.ssid=Some("Synthetic AP".into());
        state.network_generation=1;
        state.complete_job(job(1),report(1,initial,"192.0.2.8/24","Synthetic AP",true),None);
        assert!(state.cached_at(initial).controls.scoped_wifi_readback().is_some());
        // The old route read was already allocated before the passive edge.
        let next=initial+Duration::from_millis(1);
        state.network_generation=2;
        let old=state.report.health.clone();
        state.report.health.wifi=Wifi::Disconnected;
        state.retire_changed_wifi(&old,next,true);
        assert!(state.cached_at(next).controls.scoped_wifi_readback().is_none());
        let reconnect=next+Duration::from_millis(1);
        state.network_generation=3;
        let old=state.report.health.clone();
        state.report.health.wifi=Wifi::Connected;
        state.retire_changed_wifi(&old,reconnect,true);
        state.complete_job(job(2),report(2,initial,"192.0.2.8/24","Synthetic AP",true),None);
        // A worker allocated before the cutover cannot regain validity by
        // sampling at (or after) the new health observation.
        state.complete_job(job(3),report(3,reconnect,"192.0.2.8/24","Synthetic AP",true),None);
        assert!(state.cached_at(reconnect).controls.scoped_wifi_readback().is_none());
        assert!(state.network_details_at.is_none(),"retired work must not delay fresh acquisition");
        let current=reconnect+Duration::from_millis(1);
        state.network_generation=4;
        state.complete_job(job(4),report(4,current,"192.0.2.44/24","Synthetic AP",true),None);
        let snap=state.cached_at(current);
        assert_eq!(snap.controls.scoped_wifi_readback().unwrap().network.detail.ip4_address,"192.0.2.44/24");
        let failed=current+Duration::from_millis(1);
        state.network_generation=5;
        state.complete_job(job(5),report(5,failed,"","Synthetic AP",false),None);
        state.complete_job(job(4),report(4,current,"192.0.2.44/24","Synthetic AP",true),None);
        assert!(state.cached_at(failed).controls.scoped_wifi_readback().is_none());
        assert_eq!(state.network_details_at,Some(failed));
        let wake=failed+Duration::from_millis(1);
        state.network_generation=6;
        state.retire_network_details_on_wake(wake);
        state.invalidate_wifi_association();
        state.report.default_route_interfaces=None;
        state.report.ethernet_readback=None;
        state.complete_job(job(6),report(6,failed,"192.0.2.66/24","Old fixture",true),None);
        state.complete_job(job(6),report(6,wake,"192.0.2.66/24","Old fixture",true),None);
        let snap=state.cached_at(wake);
        assert!(snap.controls.scoped_wifi_readback().is_none());
        assert_eq!(snap.controls.default_route_interfaces(),[None,None]);
        assert!(snap.controls.ethernet_readback().is_none());
        let fresh=wake+Duration::from_millis(1);
        state.network_generation=7;
        state.complete_job(job(7),report(7,fresh,"192.0.2.77/24","New fixture",true),None);
        let snap=state.cached_at(fresh);
        assert_eq!(snap.controls.scoped_wifi_readback().unwrap().network.detail.ip4_address,"192.0.2.77/24");
        assert_eq!(snap.controls.default_route_interfaces(),[Some("vpn-fixture"),Some("wlan-fixture")]);
        assert!(snap.controls.ethernet_readback().is_some());
    }

    #[test]
    fn ap_and_both_families_expire_and_retire_as_one_receipt() {
        let now = Instant::now();
        let mut state = State::default();
        state.report.health.wifi = Wifi::Connected;
        state.report.wifi_route_details = Some((
            ScopedWifiReadback {
                network: WifiNetworkDetails {
                    detail: WifiConnectionDetail {
                        device: "wlan-fixture".to_owned(),
                        ip4_address: "192.0.2.8/24".to_owned(),
                        ..Default::default()
                    },
                    proxy: HttpProxyState::Unknown,
                },
                ap: Some(WifiBroadcast { ssid: "Synthetic".to_owned(), signal: Some(0) }),
                ipv6: WifiIpv6Readback {
                    address: Some(("2001:db8::8".parse().unwrap(), 64)),
                    gateway: Some("fe80::1".parse().unwrap()),
                },
                link_rate_kbps: Some(866_700),
                reachability: WifiReachability::Portal,
            },
            NetworkObservation { generation: 1, at: now },
        ));
        let ready = state.cached_at(now);
        let group = ready.controls.scoped_wifi_readback().expect("fresh grouped receipt");
        assert_eq!(group.ap.as_ref().unwrap().signal, Some(0));
        assert!(group.ipv6.address.is_some());
        assert_eq!(group.link_rate_kbps, Some(866_700));
        assert_eq!(group.reachability, WifiReachability::Portal);
        assert!(state.cached_at(now + WIFI_DETAIL_VALID).controls.scoped_wifi_readback().is_none());
        state.queued.wifi = Some(WifiRequest::DisconnectActive);
        assert!(state.cached_at(now).controls.scoped_wifi_readback().is_none());
        state.queued.wifi = None;
        state.invalidate_wifi_association();
        assert!(state.report.wifi_route_details.is_none());
        assert!(state.cached_at(now).controls.scoped_wifi_readback().is_none());
    }
}

#[cfg(test)]
#[test]
fn w52_default_route_publication_retires_failed_read_pre_cutover_and_expired_receipts() {
    let started = Instant::now();
    let mut state = State::default();
    let job = |generation| Job {
        read_default_interfaces: true, network_generation: generation, ..Job::default()
    };
    let report = |generation, at, dev: Option<&str>| Report {
        network_generation: generation,
        default_route_interfaces: Some((
            [DefaultRoute::from(dev.map(str::to_owned)), DefaultRoute::Unknown], NetworkObservation { generation, at },
        )),
        ..Report::default()
    };
    let next = started + Duration::from_millis(1);
    state.complete_job(job(1), report(1, started, Some("a-one")), None);
    assert_eq!(state.cached_at(started).controls.default_route_interfaces(),
        [Some("a-one"), None]);
    assert_eq!(state.cached_at(started + ETHERNET_VALID).controls.default_route_interfaces(),
        [None, None]);
    state.wifi_cutover = Some(NetworkObservation { generation: 2, at: next });
    assert_eq!(state.cached_at(next).controls.default_route_interfaces(), [None, None]);
    state.complete_job(job(3), report(3, next, Some("b-two")), None);
    assert_eq!(state.cached_at(next).controls.default_route_interfaces(), [Some("b-two"), None]);
    state.complete_job(job(4), report(4, next, None), None);
    state.complete_job(job(3), report(3, next, Some("b-two")), None);
    assert_eq!(state.cached_at(next).controls.default_route_interfaces(), [None, None]);
}

#[cfg(test)]
#[test]
fn w52_qam_radio_receipt_survives_other_results_and_never_confirms_old_token() {
    use RadioState::{Off, On};
    let now = Instant::now();
    let mut state = State::default();
    state.report.radios = Some(Radios { wifi: On, bluetooth: Off, airplane_mode: Off, ssh_active: false });
    let id = state.admit_radio(RadioRequest::Wifi(false), true, now).unwrap().unwrap();
    assert_eq!(state.cached_at(now).controls.qam_radio_result(id), Some(Ok(None)));
    assert_eq!(state.admit_radio(RadioRequest::Bluetooth(true), true, now), Err(RadioError::Unconfirmed));
    assert_eq!(state.cached_at(now).controls.qam_radio_result(id), Some(Ok(None)));

    let (job, a, l) = state.next_slow();
    let generation = job.network_generation;
    assert_eq!(job.qam_radio_id, Some(id));
    state.complete_slow(Report {
        network_generation: generation,
        // An unrelated operation may override the shared diagnostic.
        radio_error: RadioError::Unavailable,
        qam_radio_result: Some((id, Ok(false))),
        ..Report::default()
    }, a, l);
    assert_eq!(state.cached_at(now).controls.qam_radio_result(id), Some(Ok(Some(false))));

    let next = state.admit_radio(RadioRequest::Bluetooth(true), true, now).unwrap().unwrap();
    assert_ne!(next, id);
    state.complete_job(job, Report {
        network_generation: generation,
        qam_radio_result: Some((id, Ok(false))),
        ..Report::default()
    }, None);
    assert_eq!(state.cached_at(now).controls.qam_radio_result(id), None);
    assert_eq!(state.cached_at(now).controls.qam_radio_result(next), Some(Ok(None)));

    let mut state = State::default();
    state.report.radios = Some(Radios { wifi: Off, bluetooth: Off, airplane_mode: Off, ssh_active: false });
    state.network_generation = 1;
    state.radio_observation = Some(NetworkObservation { generation: 1, at: now });
    state.refresh.last = Some(now);
    assert_eq!(state.cached_at(now).controls.qam_airplane_readback(now), Some(false));

    state.report.radios.as_mut().unwrap().ssh_active = true;
    assert_eq!(state.admit_radio(RadioRequest::Airplane(true), true, now), Err(RadioError::SshSessionActive));
    assert!(state.queued.radio.is_none());
    state.report.radios.as_mut().unwrap().ssh_active = false;

    let mut old_id = None;
    for target in [true, false] {
        let id = state.admit_radio(RadioRequest::Airplane(target), true, now).unwrap().unwrap();
        if let Some(previous) = old_id {
            assert_ne!(id, previous);
            state.finish_qam_radio(previous, Ok(target), now);
            assert_eq!(state.cached_at(now).controls.qam_radio_result(previous), None);
        }
        assert_eq!(state.cached_at(now).controls.qam_radio_result(id), Some(Ok(None)));
        assert_eq!(state.admit_radio(RadioRequest::Airplane(target), true, now), Err(RadioError::Unconfirmed));
        let (job, a, l) = state.next_slow();
        assert!(matches!(job.radio, Some(RadioRequest::Airplane(value)) if value == target));
        assert_eq!(job.qam_radio_id, Some(id));
        let mut sample = state.report.radios.unwrap();
        sample.airplane_mode = if target { On } else { Off };
        state.complete_slow(Report {
            network_generation: job.network_generation,
            radios: Some(sample),
            radio_sampled_at: Some(now),
            qam_radio_result: Some((id, Ok(target))),
            ..Report::default()
        }, a, l);
        let projected = state.cached_at(now);
        assert_eq!(projected.controls.qam_radio_result(id), Some(Ok(Some(target))));
        assert_eq!(projected.controls.qam_airplane_readback(now), Some(target));
        assert_eq!(state.admit_radio(RadioRequest::Airplane(target), true, now), Err(RadioError::Unconfirmed));
        assert!(state.queued.radio.is_none());
        old_id = Some(id);
    }

    let late = now + NETWORK_OBSERVATION_VALID + Duration::from_secs(1);
    assert_eq!(state.cached_at(late).controls.qam_airplane_readback(late), None);
    assert_eq!(state.admit_radio(RadioRequest::Airplane(true), true, late), Err(RadioError::Unconfirmed));
    assert!(state.queued.radio.is_none());
    state.radio_observation = Some(NetworkObservation { generation: 10, at: late });
    state.report.radios.as_mut().unwrap().airplane_mode = RadioState::Unknown;
    state.report.radios.as_mut().unwrap().bluetooth = On;
    assert_eq!(state.cached_at(late).controls.qam_airplane_readback(late), None);
    assert_eq!(state.admit_radio(RadioRequest::Airplane(true), true, late), Err(RadioError::Unconfirmed));
    assert!(state.queued.radio.is_none());
}

#[cfg(test)]
#[test]
fn w53_qam_airplane_worker_requires_fresh_opposite_readback() {
    struct RadioBackend { radios: Radios, writes: Vec<RadioRequest> }
    impl Backend for RadioBackend {
        fn audio(&mut self) -> Option<Audio> { None }
        fn set_volume(&mut self, _: &Target, _: u8) -> bool { false }
        fn set_mute(&mut self, _: &Target, _: bool) -> bool { false }
        fn select(&mut self, _: &Target) -> bool { false }
        fn light(&mut self) -> Option<Light> { None }
        fn set_light(&mut self, _: &Backlight, _: u32) -> bool { false }
        fn telemetry(&mut self) -> Health { Health::default() }
        fn radios(&mut self) -> Radios { self.radios }
        fn set_radio(&mut self, req: RadioRequest) -> bool {
            self.writes.push(req);
            let RadioRequest::Airplane(target) = req else { panic!("unexpected radio operation"); };
            self.radios.airplane_mode = if target { RadioState::On } else { RadioState::Off };
            true
        }
    }

    let mut backend = RadioBackend {
        radios: Radios { airplane_mode: RadioState::Off, ..Radios::default() },
        writes: Vec::new(),
    };
    let enable = RadioRequest::Airplane(true);
    backend.radios.ssh_active = true;
    let (_, ok, reason) = adjust_radio(&mut backend, enable, true, &|| true);
    assert!(!ok);
    assert_eq!(reason, RadioError::SshSessionActive);
    backend.radios.ssh_active = false;
    let (_, ok, reason) = adjust_radio(&mut backend, enable, true, &|| false);
    assert!(!ok);
    assert_eq!(reason, RadioError::Unconfirmed);
    backend.radios.airplane_mode = RadioState::On; // hardware wins the preflight race
    let (_, ok, reason) = adjust_radio(&mut backend, enable, true, &|| true);
    assert!(!ok);
    assert_eq!(reason, RadioError::Unconfirmed);
    assert!(backend.writes.is_empty());

    backend.radios.airplane_mode = RadioState::Off;
    let disable = RadioRequest::Airplane(false);
    for req in [enable, disable] {
        let (readback, ok, reason) = adjust_radio(&mut backend, req, true, &|| true);
        assert!(ok && req.satisfied_by(&readback));
        assert_eq!(reason, RadioError::None);
    }
    assert_eq!(backend.writes, [enable, disable]);
}

#[cfg(test)]
#[test]
fn w52_qam_radio_revocation_and_expiry_keep_exact_negative_receipts() {
    use RadioState::{Off, On};
    let now = Instant::now();
    let mut state = State::default();
    state.report.radios = Some(Radios { wifi: On, bluetooth: Off, airplane_mode: Off, ssh_active: true });
    assert_eq!(state.admit_radio(RadioRequest::Wifi(false), true, now), Err(RadioError::SshSessionActive));
    assert!(state.queued.radio.is_none());
    assert_eq!(state.admit_radio(RadioRequest::Bluetooth(false), true, now), Err(RadioError::Unconfirmed));

    state.queue_radio_snapshot(true, now);
    let (_, a, l) = state.next_slow();
    let id = state.admit_radio(RadioRequest::Bluetooth(true), true, now).unwrap().unwrap();
    state.complete_slow(Report { radio_error: RadioError::Unavailable, ..Report::default() }, a, l);
    assert!(state.queued.radio.is_none());
    assert_eq!(state.cached_at(now).controls.qam_radio_result(id), Some(Err(RadioError::Unavailable)));

    let next = state.admit_radio(RadioRequest::Bluetooth(true), true, now).unwrap().unwrap();
    let late = now + RADIO_FRESH_WINDOW + RADIO_JOB_DEADLINE;
    assert_eq!(state.cached_at(late).controls.qam_radio_result(next), Some(Err(RadioError::Unconfirmed)));
    state.finish_qam_radio(next, Ok(true), late);
    assert_eq!(state.cached_at(late).controls.qam_radio_result(next), Some(Err(RadioError::Unconfirmed)));
}

#[cfg(test)]
#[test]
fn m29i_native_monitor_separates_pending_disabled_and_missing_output_density_provider() {
    use super::{
        CurrentOutputDensityReadback, OutputDensityUnavailableReason, TouchscreenReadback,
        TouchscreenSource, TouchscreenUnavailableReason, resolve_touchscreen_readback,
    };

    let monitor = SystemMonitor::default();
    assert_eq!(
        monitor.current_output_density(),
        CurrentOutputDensityReadback::Unavailable(OutputDensityUnavailableReason::MissingProvider)
    );
    assert_eq!(monitor.has_touchscreen(), monitor.touchscreen_readback().is_detected());

    // Before HARDWARE finishes, native monitor distinguishes Pending vs ProbeDisabled,
    // while observed runtime touch immediately latches positive evidence.
    assert_eq!(resolve_touchscreen_readback(None, false, false), TouchscreenReadback::Pending);
    assert_eq!(
        resolve_touchscreen_readback(None, false, true),
        TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::ProbeDisabled)
    );
    assert_eq!(
        resolve_touchscreen_readback(None, true, true),
        TouchscreenReadback::Detected(TouchscreenSource::RuntimeTouch)
    );
}

#[cfg(test)]
mod m55i_route_volume_tests {
    use super::*;
    use super::super::super::quick_access::app_volume_target::{execute_pulse, observe_pulse_tracks, observe_pulse_inventory, PulseInventory};

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum Fault {
        #[default]
        None,
        SkewedSide,
        RebuiltSink,
        ReusedInput,
        MutedUnexpectedly,
        NoReadback,
        NoWriteAck,
    }

    // Synthetic pactl adapter: only these exact in-memory replies exist.
    // All reads, secure process/sink verification and command math run the
    // real production implementation; no actual command is ever launched.
    #[derive(Default)]
    struct Pulse {
        fault: Fault,
        written: bool,
        writes: Vec<Vec<String>>,
        native: Option<(u32, u32)>,
        muted: bool,
    }

    impl Pulse {
        fn raw(&self) -> String {
            let (mut left, mut right) = self.native.unwrap_or((16384, 49152));
            if self.written && self.fault == Fault::SkewedSide {
                left -= 1;
                right += 1; // exactly the same aggregate, wrong native pair
            }
            let percent = |native: u32| (u64::from(native) * 100 + 32768) / 65536;
            let serial = if self.written && self.fault == Fault::ReusedInput { 91 } else { 74 };
            let mute = if self.muted || (self.written && self.fault == Fault::MutedUnexpectedly) {"yes"} else {"no"};
            format!(
                "Sink Input #41\nSink: 9\nMute: {mute}\nChannel Map: front-left,front-right\n\
                 Volume: front-left: {left} / {}% / 0 dB, front-right: {right} / {}% / 0 dB\n\
                 Properties:\n\tapplication.name = \"Fixture Game\"\n\tapplication.process.binary = \"player\"\n\
                 \tapplication.process.id = \"19\"\n\tpipewire.sec.pid = \"19\"\n\
                 \tsteam.app_id = \"42\"\n\tobject.serial = \"{serial}\"\n\
                 Sink Input #42\nSink: 11\nMute: yes\nVolume: mono: 32768 / 50% / 0 dB\n\
                 Properties:\n\tapplication.name = \"Fixture Game\"\n\tapplication.process.binary = \"player\"\n\
                 \tapplication.process.id = \"19\"\n\tpipewire.sec.pid = \"19\"\n\
                 \tsteam.app_id = \"42\"\n\tobject.serial = \"75\"\n", percent(left), percent(right))
        }

        fn call(&mut self, program: &str, args: &[&str]) -> Option<String> {
            match (program, args) {
                ("pactl", ["info"]) => Some("Cookie: 1234:4567\n".into()),
                ("pactl", ["list", "sinks"]) => {
                    let serial = if self.written && self.fault == Fault::RebuiltSink { 601 } else { 501 };
                    Some(format!("Sink #9\n\tobject.serial = \"{serial}\"\nSink #11\n\tobject.serial = \"502\"\n"))
                }
                ("pactl", ["list", "sink-inputs"]) => {
                    if self.written && self.fault == Fault::NoReadback { None } else { Some(self.raw()) }
                }
                ("/usr/bin/cat", ["/proc/19/stat"]) =>
                    Some(format!("19 (synthetic) S {}732\n", "0 ".repeat(18))),
                ("pactl", ["set-sink-input-volume", "41", l, r]) => {
                    self.writes.push(args.iter().map(|s| s.to_string()).collect());
                    if self.fault == Fault::NoWriteAck { return None; }
                    self.native = Some((l.parse().unwrap(), r.parse().unwrap()));
                    self.written = true;
                    Some(String::new())
                }
                ("pactl", ["set-sink-input-mute", "41", "1"]) => {
                    self.writes.push(args.iter().map(|s| s.to_string()).collect());
                    if self.fault == Fault::NoWriteAck { return None; }
                    self.muted = true;
                    self.written = true;
                    Some(String::new())
                }
                _ => panic!("unexpected synthetic command: {program} {args:?}"),
            }
        }

        fn snapshot(&mut self) -> Option<MixerSnapshot> {
            let streams = observe_pulse_tracks(&mut |tool, args| self.call(tool, args), None)?;
            Some(MixerSnapshot { streams, stream_backend: Some(StreamBackend::ObservedPulseSinkInput), ..Default::default() })
        }

        fn publication(&mut self, intent: &Intent) -> Option<MixerSnapshot> {
            let priority = intent.write_publication_priority();
            let PulseInventory::Streams(streams) = observe_pulse_inventory(
                &mut |tool, args| self.call(tool, args), priority) else { return None };
            Some(MixerSnapshot { streams, stream_backend: Some(StreamBackend::ObservedPulseSinkInput), ..Default::default() })
        }
    }

    fn admission(pulse: &mut Pulse, change: TrackChange) -> (QamMixerTicket, Intent) {
        let before = pulse.snapshot().unwrap();
        let row = &before.streams[0];
        let scope = AudioScope { account: 17, login: 5, playing: Some(42), playing_revision: 8 };
        let lease = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut intent = Intent::mixer_probe_fixture(Publication {
            owner: Some(scope), backend: before.stream_backend.unwrap(), streams: &before.streams,
        }, change);
        intent.bind_owner_lease(Arc::clone(&lease));
        let at = Instant::now();
        let ticket = QamMixerTicket {
            receipt: QamMixerReceipt {
                request_id: 17, invocation_generation: 21, outcome: QamMixerOutcome::Accepted,
                endpoint: QamMixerEndpoint::Track { id: row.stream_id.clone(),
                    original: row.pulse_receipt.unwrap(), app_identity: row.app_identity.clone() },
            },
            lease, admitted: at, sample: at, before: (row.observed_pulse_volume(), row.observed_pulse_mute()), change,
        };
        intent.bind_write_evidence(ticket.receipt.request_id, ticket.receipt.invocation_generation);
        (ticket, intent)
    }

    #[test]
    fn m55i_stereo_peak_cap_confirms_the_exact_command_projection() {
        for (want, ceiling, native, mean) in [
            (100, 100, (21845, 65536), 67),
            (140, 80, (17476, 52428), 53),
            (25, 100, (8192, 24576), 25),
            (0, 100, (0, 0), 0),
        ] {
            let mut pulse = Pulse::default();
            let (ticket, intent) = admission(&mut pulse, TrackChange::Volume(want));
            let checked = execute_pulse(&intent, ceiling, || true, |tool, args| pulse.call(tool, args));
            assert!(checked);
            assert_eq!(pulse.writes, [vec!["set-sink-input-volume".to_owned(), "41".into(),
                native.0.to_string(), native.1.to_string()]]);
            assert_eq!(pulse.native, Some(native));
            let after = pulse.publication(&intent).unwrap(); // separate publication
            assert_eq!(after.streams[1].observed_pulse_volume(), Some(50));
            assert_eq!(after.streams[1].observed_pulse_mute(), Some(true));
            assert_eq!(after.streams[0].observed_pulse_volume(), Some(mean));
            assert_eq!(ticket.report_from_worker(Instant::now(), checked, Some(&after), Some(&intent)).confirmed_levels(),
                Some((Some(mean), Some(false))));
            if mean != want {
                assert!(ticket.report(Instant::now(), true, Some(&after)).is_unconfirmed(),
                    "old scalar predicate remains a discriminating negative");
            }
        }
    }

    #[test]
    fn m55i_wrong_vector_identity_or_write_read_failure_never_confirms() {
        for fault in [Fault::SkewedSide, Fault::RebuiltSink, Fault::ReusedInput,
            Fault::MutedUnexpectedly, Fault::NoReadback, Fault::NoWriteAck] {
            let mut pulse = Pulse::default();
            let (ticket, intent) = admission(&mut pulse, TrackChange::Volume(100));
            pulse.fault = fault;
            let checked = execute_pulse(&intent, 100, || true, |tool, args| pulse.call(tool, args));
            assert!(!checked);
            assert_eq!(pulse.writes.len(), 1);
            let after = pulse.publication(&intent);
            if fault == Fault::SkewedSide {
                assert_eq!(after.as_ref().unwrap().streams[0].observed_pulse_volume(), Some(67));
            }
            assert!(ticket.report_from_worker(Instant::now(), checked, after.as_ref(), Some(&intent)).confirmed_levels().is_none());
            // A true backend status cannot replace the private exact proof.
            assert!(ticket.report_from_worker(Instant::now(), true, after.as_ref(), Some(&intent)).confirmed_levels().is_none());
        }
    }

    #[test]
    fn m55i_receipt_proof_is_admission_owned_and_still_needs_live_publication() {
        let mut pulse = Pulse::default();
        let (mut ticket, intent) = admission(&mut pulse, TrackChange::Volume(100));
        assert!(execute_pulse(&intent, 100, || true, |tool, args| pulse.call(tool, args)));
        let after = pulse.publication(&intent).unwrap();
        assert_eq!(ticket.report_from_worker(Instant::now(), true, Some(&after), Some(&intent)).confirmed_levels(),
            Some((Some(67), Some(false))));
        assert!(ticket.report_from_worker(Instant::now(), false, Some(&after), Some(&intent)).is_unconfirmed());
        assert!(ticket.report_from_worker(Instant::now(), true, None, Some(&intent)).is_unconfirmed());
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&after), None).is_unconfirmed());
        let mut different = after.clone();
        different.streams[0].volume_pct = 68;
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&different), Some(&intent)).is_unconfirmed());
        different.streams[0].volume_pct = 67;
        different.streams[0].pulse_receipt.as_mut().unwrap().observed_mute = None;
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&different), Some(&intent)).is_unconfirmed());
        different = after.clone();
        different.streams[0].pulse_receipt.as_mut().unwrap().track_owner.as_mut().unwrap().sink_serial += 1;
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&different), Some(&intent)).is_rejected_stale());
        ticket.receipt.request_id += 1;
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&after), Some(&intent)).is_unconfirmed());
        ticket.receipt.request_id -= 1;
        ticket.receipt.invocation_generation += 1;
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&after), Some(&intent)).is_unconfirmed());
        ticket.receipt.invocation_generation -= 1;
        assert!(!execute_pulse(&intent, 100, || true, |_, _| panic!("one admission must not run twice")));
        assert_eq!(pulse.writes.len(), 1);
        assert!(ticket.report_from_worker(ticket.deadline(), true, Some(&after), Some(&intent)).is_timed_out());
        ticket.lease.store(false, Ordering::Release);
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&after), Some(&intent)).is_rejected_stale());
    }

    #[test]
    fn m55i_independent_publication_must_verify_vector_not_only_mean() {
        let mut pulse = Pulse::default();
        let (ticket, intent) = admission(&mut pulse, TrackChange::Volume(100));
        assert!(execute_pulse(&intent, 100, || true, |tool, args| pulse.call(tool, args)));
        pulse.fault = Fault::SkewedSide; // correct worker read, changed only before the publication
        let observed = pulse.publication(&intent).unwrap();
        assert_eq!(observed.streams[0].observed_pulse_volume(), Some(67));
        assert_eq!(observed.streams[0].observed_pulse_mute(), Some(false));
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&observed), Some(&intent)).is_unconfirmed());
        pulse.fault = Fault::None;
        let recovered = pulse.publication(&intent).unwrap();
        assert!(ticket.report_from_worker(Instant::now(), true, Some(&recovered), Some(&intent)).is_unconfirmed());
    }

    #[test]
    fn m55i_mute_preserves_the_verified_native_balance() {
        let mut pulse = Pulse::default();
        let (ticket, intent) = admission(&mut pulse, TrackChange::Mute { was: false, set: true });
        let before = audio_mixer::parse_pulse_stream_sample(&pulse.raw());
        assert!(execute_pulse(&intent, 100, || true, |tool, args| pulse.call(tool, args)));
        assert_eq!(pulse.writes, [vec!["set-sink-input-mute".to_owned(), "41".into(), "1".into()]]);
        assert_eq!(audio_mixer::parse_pulse_stream_sample(&pulse.raw()).gains["41"], before.gains["41"]);
        let after = pulse.publication(&intent).unwrap();
        assert_eq!(ticket.report_from_worker(Instant::now(), true, Some(&after), Some(&intent)).confirmed_levels(),
            Some((Some(50), Some(true))));
        let mut pulse = Pulse::default();
        let (_, intent) = admission(&mut pulse, TrackChange::Mute { was: false, set: true });
        pulse.fault = Fault::SkewedSide;
        assert!(!execute_pulse(&intent, 100, || true, |tool, args| pulse.call(tool, args)));
    }

    // Exercise the complete host/state path under the existing fake Executor.
    // Other passive host queries are unavailable in this synthetic fixture.
    impl host::Executor for Pulse {
        fn command(&mut self, program: &str, args: &[&str]) -> Option<String> {
            match (program, args) {
                ("pactl", ["info"] | ["list", "sinks"] | ["list", "sink-inputs"])
                | ("pactl", ["set-sink-input-volume", ..] | ["set-sink-input-mute", ..])
                | ("/usr/bin/cat", ["/proc/19/stat"]) => self.call(program, args),
                _ => None,
            }
        }
    }

    #[test]
    fn m55i_full_worker_admission_and_independent_publication_use_the_same_ticket() {
        for fault in [Fault::None, Fault::SkewedSide, Fault::RebuiltSink, Fault::ReusedInput, Fault::NoReadback] {
            let mut state = State::default();
            let scope = AudioScope { account: 17, login: 5, playing: Some(42), playing_revision: 8 };
            let lease = Arc::new(std::sync::atomic::AtomicBool::new(true));
            state.replace_qam_audio_invocation(Some((scope, Arc::clone(&lease))));
            let mut backend = host::Host { exec: Pulse::default() };
            let before = backend.mixer_snapshot();
            let row = &before.streams[0];
            let change = TrackChange::Volume(100);
            let mut intent = Intent::mixer_probe_fixture(Publication {
                owner: Some(scope), backend: before.stream_backend.unwrap(), streams: &before.streams,
            }, change);
            intent.bind_owner_lease(lease);
            backend.exec.fault = fault;
            let now = Instant::now();
            let id = state.admit_qam_mixer(
                MixerRequest::QamStreamVolume { intent, max_safe_volume_pct: 100 },
                QamMixerEndpoint::Track { id: row.stream_id.clone(), original: row.pulse_receipt.unwrap(),
                    app_identity: row.app_identity.clone() },
                change, (Some(50), Some(false)), now, now,
            ).accepted_request_id().unwrap();
            let job = state.next_fast();
            let report = execute(&mut backend, &job, || true);
            assert_eq!(backend.exec.writes.len(), 1);
            assert_eq!(report.qam_mixer_receipt.as_ref().unwrap().request_id(), id);
            state.complete_fast(report);
            let receipt = state.qam_mixer_receipt.as_ref().unwrap();
            assert_eq!(receipt.request_id(), id);
            if fault == Fault::None {
                assert_eq!(receipt.confirmed_levels(), Some((Some(67), Some(false))));
            } else {
                assert!(receipt.confirmed_levels().is_none());
            }
        }
    }
}
