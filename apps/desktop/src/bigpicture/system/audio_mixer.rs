//! Steam Game Mode real-hardware audio mixer, safe PipeWire/PulseAudio parsers,
//! validated argv command builders, and headphone-unplug speaker protection for
//! Odin 3 ARM64 Linux.
//!
//! Pure data structures, read-only parsers, and validated command builders are
//! platform-independent so they compile and unit-test cleanly on both Linux
//! ARM64 and Windows CI without touching live host audio daemons.

pub(crate) mod mono;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) mod route_change;

use std::fmt;
use std::path::{Path, PathBuf};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::time::SystemTime;

use super::accessibility::const_label;
#[cfg(test)]
use super::accessibility::fixed_label;
use serde::{Deserialize, Serialize};

/// Filename for persisted Game Mode audio preferences under Aurora's config directory.
pub const AUDIO_PREFS_FILENAME: &str = "audio_prefs.json";

/// Hard upper bound for sink volume, source gain, and stream volume (150%).
pub const MAX_VOLUME_PCT: u8 = 150;
/// Minimum configurable safe volume ceiling in [`AudioUiPrefs`].
pub const MIN_SAFE_VOLUME_PCT: u8 = 50;
/// Maximum configurable safe volume ceiling in [`AudioUiPrefs`].
pub const MAX_SAFE_VOLUME_PCT: u8 = 150;
/// Default safe volume ceiling in [`AudioUiPrefs`].
pub const DEFAULT_SAFE_VOLUME_PCT: u8 = 100;
/// Maximum accepted length for a PipeWire/PulseAudio sink or source identifier.
const MAX_AUDIO_ID_LEN: usize = 256;

/// Hardware category of an audio output sink.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioDeviceKind {
    BuiltInSpeakers,
    WiredHeadphones,
    HdmiDisplayPort,
    BluetoothA2dp,
    BluetoothHandsfree,
    UsbAudio,
}

impl AudioDeviceKind {
    /// The legacy argument is retained for source compatibility; the current UI
    /// language controls the label, just as it does for the other settings rows.
    pub fn display_name(self, _legacy_locale: bool) -> &'static str {
        i18n::tr(self.label_en())
    }

    pub const fn label_en(self) -> &'static str {
        self.label_for_lang(i18n::Lang::English)
    }

    pub const fn label_zh_cn(self) -> &'static str {
        self.label_for_lang(i18n::Lang::SimplifiedChinese)
    }

    /// Language-aware replacement for callers that previously had only a bool.
    pub const fn label_for_lang(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::BuiltInSpeakers => const_label!(lang, t!("Built-in Speakers")),
            Self::WiredHeadphones => const_label!(lang, t!("Wired Headphones")),
            Self::HdmiDisplayPort => const_label!(lang, t!("HDMI / DisplayPort")),
            Self::BluetoothA2dp => const_label!(lang, t!("Bluetooth Audio (A2DP)")),
            Self::BluetoothHandsfree => const_label!(lang, t!("Bluetooth Headset (HFP/HSP)")),
            Self::UsbAudio => const_label!(lang, t!("USB Audio")),
        }
    }

    /// Whether this output kind represents personal headphones/earbuds/headsets that
    /// should trigger speaker auto-mute when disconnected.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub const fn is_personal_headphone(self) -> bool {
        matches!(
            self,
            Self::WiredHeadphones | Self::BluetoothA2dp | Self::BluetoothHandsfree
        )
    }

    /// A USB DAC/headset is removable, even when its public device category
    /// is not a headphone. HDMI/display transitions are deliberately excluded.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::system) const fn protects_speaker_fallback(self) -> bool {
        self.is_personal_headphone() || matches!(self, Self::UsbAudio)
    }

}

/// Active Bluetooth audio codec negotiated by PipeWire / BlueZ5.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BluetoothAudioCodec {
    Sbc,
    Aac,
    AptX,
    AptXAdaptive,
    Ldac,
    #[default]
    Unknown,
}

impl BluetoothAudioCodec {
    /// Human-readable codec label for Settings -> Audio / Bluetooth.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sbc => "SBC",
            Self::Aac => "AAC",
            Self::AptX => "aptX",
            Self::AptXAdaptive => "aptX Adaptive",
            Self::Ldac => "LDAC",
            Self::Unknown => "Unknown",
        }
    }

    /// Parse a PipeWire / BlueZ5 codec string or profile name into [`BluetoothAudioCodec`].
    #[cfg(any(test, target_os = "linux"))]
    pub fn parse(raw: &str) -> Self {
        let low = raw.trim().to_ascii_lowercase();
        if low.contains("ldac") {
            Self::Ldac
        } else if low.contains("aptx_adaptive")
            || low.contains("aptx-adaptive")
            || low.contains("aptx adaptive")
        {
            Self::AptXAdaptive
        } else if low.contains("aptx") {
            Self::AptX
        } else if low.contains("aac") {
            Self::Aac
        } else if low.contains("sbc") || low.contains("msbc") || low.contains("cvsd") {
            Self::Sbc
        } else {
            Self::Unknown
        }
    }
}

/// Available PipeWire / PulseAudio profile on a Bluetooth audio card (`A2DP` vs `HFP/HSP`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothAudioCardProfileOption {
    pub name: String,
    pub description: String,
    pub available: bool,
    pub is_a2dp: bool,
    pub is_headset: bool,
}

/// Active Bluetooth audio card codec & profile state parsed from `pactl list cards`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothAudioCardInfo {
    pub card_name: String,
    pub device_name: String,
    pub active_profile: String,
    pub active_codec: BluetoothAudioCodec,
    pub profiles: Vec<BluetoothAudioCardProfileOption>,
}

impl BluetoothAudioCardInfo {
    /// Short localized summary of the active profile mode (`A2DP` vs `HFP/HSP`).
    pub fn active_mode_label(&self, _legacy_locale: bool) -> &'static str {
        let low = self.active_profile.to_ascii_lowercase();
        if low.contains("a2dp") {
            i18n::t!("High Fidelity (A2DP)")
        } else if low.contains("headset") || low.contains("hfp") || low.contains("hsp") {
            i18n::t!("Handsfree (HFP/HSP)")
        } else if low == "off" {
            i18n::t!("Off|Bluetooth profile")
        } else {
            i18n::t!("Default|Bluetooth profile")
        }
    }
}

/// Output sink exposed in Settings -> Audio and the Quick Access Menu.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioOutputDevice {
    pub id: String,
    pub friendly_name: String,
    pub device_kind: AudioDeviceKind,
    /// Output volume percentage, clamped to `0..=150`.
    pub volume_pct: u8,
    pub muted: bool,
    pub is_default: bool,
    pub bluetooth_codec: Option<BluetoothAudioCodec>,
}

/// A playback stream observed through Pulse, not a WirePlumber node ID.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PulseStreamReceipt {
    pub sink: u32,
    pub serial: u64,
    /// Structured Steam property, never inferred from a display label.
    pub game: Option<u32>,
    #[serde(default)]
    pub process_pid: Option<u32>,
    /// Only the PipeWire security property, never the client supplied PID.
    #[serde(default)]
    pub secure_pid: Option<u32>,
    #[serde(default)]
    pub observed_gain: bool,
    #[serde(default)]
    pub observed_mute: Option<bool>,
    #[serde(default)]
    pub track_owner: Option<PulseTrackOwner>,
}

/// Live identity that an unqualified numeric sink-input cannot prove.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PulseTrackOwner {
    pub daemon_cookie: u32,
    pub process_start: u64,
    pub sink_serial: u64,
}

/// Read-only navigation identity of a positively observed Pulse track.
/// A route change on the *same* track can keep a focused row; this type is
/// deliberately not a command receipt and contains no sink/write target.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(in crate::bigpicture) struct PulseTrackFocus {
    pub(in crate::bigpicture) serial:u64,
    daemon_cookie:u32,
    process_pid:u32,
    process_start:u64,
    secure_pid:Option<u32>,
    game:Option<u32>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PulseStreamReceipt {
    pub(in crate::bigpicture) fn focus_identity(self)->Option<PulseTrackFocus>{
        let owner=self.track_owner?;
        let process_pid=self.process_pid.filter(|pid|*pid>1)?;
        (self.serial!=0 && owner.daemon_cookie!=0 && owner.process_start!=0 && owner.sink_serial!=0
            && self.secure_pid.is_none_or(|pid|pid==process_pid)).then_some(PulseTrackFocus{
            serial:self.serial,daemon_cookie:owner.daemon_cookie,process_pid,
            process_start:owner.process_start,secure_pid:self.secure_pid,game:self.game,
        })
    }
    // A dedicated game target needs a server-supplied PID, not merely the
    // client's self-reported application.process.id. The independently
    // observed process birth and sink/server incarnation must be present.
    pub(in crate::bigpicture) fn secure_process(self)->Option<(u32,u64)> {
        let pid=self.secure_pid.filter(|pid|*pid>1)?;
        let owner=self.track_owner?;
        (self.process_pid==Some(pid)&&self.serial!=0&&owner.daemon_cookie!=0
            && owner.process_start!=0&&owner.sink_serial!=0).then_some((pid,owner.process_start))
    }

    pub(in crate::bigpicture) fn same_track(self, other: Self) -> bool {
        self.sink == other.sink
            && self.serial == other.serial
            && self.game == other.game
            && self.process_pid == other.process_pid
            && self.secure_pid == other.secure_pid
            && self.track_owner == other.track_owner
    }
}

/// Optional host/container app claims, plus a passive channel-map witness.
/// Neither can establish a live process, account, or permission to write.
/// The layout is not an app identity or a navigational row key; it belongs
/// only to the current native mixer observation's route continuity.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Default)]
pub(crate) struct PulseAppIdentity {
    portal: Option<String>,
    application: Option<String>,
    channel_layout: Option<Vec<String>>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PartialEq for PulseAppIdentity {
    fn eq(&self, rhs: &Self) -> bool {
        self.portal == rhs.portal && self.application == rhs.application
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl Eq for PulseAppIdentity {}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl fmt::Debug for PulseAppIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Keep the existing logical focus ID exactly the same: changing
        // channel shape is a write cutover, not a different app identity.
        f.debug_struct("PulseAppIdentity").field("portal", &self.portal)
            .field("application", &self.application).finish()
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PulseAppIdentity {
    pub(crate) fn is_empty(&self) -> bool { self.portal.is_none() && self.application.is_none() }

    /// A newly decoded map does not retire an earlier unknown observation.
    /// Losing/replacing a known ordered map does retire that track, even if
    /// a profile reconfiguration preserves node serial, gain and mute.
    pub(super) fn lost_channel_layout(&self, current: &Self) -> bool {
        self.channel_layout.as_ref().is_some_and(|old|
            current.channel_layout.as_ref() != Some(old))
    }
}

/// Per-application playback stream (`pactl list sink-inputs`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppAudioStream {
    pub stream_id: String,
    pub app_name: String,
    pub binary_name: String,
    pub app_id: Option<u32>,
    // This is evidence from the live sample, not a cache/import/export field.
    #[serde(skip)]
    pub(crate) app_identity: PulseAppIdentity,
    /// Independent of receipt validity: a malformed/duplicate serial is still a
    /// competing track. None is absent, Some(0) is an explicit invalid/conflicting
    /// security PID, and Some(nonzero) is the observed security property.
    #[serde(default)]
    pub(crate) secure_pid: Option<u32>,
    #[serde(default)]
    pub(crate) pulse_receipt: Option<PulseStreamReceipt>,
    /// Per-stream volume percentage, clamped to `0..=150`.
    pub volume_pct: u8,
    pub muted: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl AppAudioStream {
    /// The legacy percentage stays wire-compatible. A receipt proves that
    /// this percentage came from a valid Volume field on the same Pulse node.
    pub(in crate::bigpicture) fn observed_pulse_volume(&self) -> Option<u8> {
        self.pulse_receipt
            .filter(|receipt| receipt.observed_gain)
            .map(|_| self.volume_pct)
    }

    pub(in crate::bigpicture) fn observed_pulse_mute(&self) -> Option<bool> {
        self.pulse_receipt?.observed_mute
    }
}

/// Fingerprint of the one observed Pulse playback stream selected for a
/// game-audio admission. Neither Pulse index nor sink is a PipeWire node ID.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct GamePlaybackHint {
    pub stream: u32,
    pub sink: u32,
    pub serial: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn unique_game_playback_hint(
    streams: &[AppAudioStream],
    game: u32,
) -> Option<GamePlaybackHint> {
    if game == 0 {
        return None;
    }
    let mut hits = streams.iter().filter(|stream| {
        stream.app_id == Some(game)
            || stream.pulse_receipt.and_then(|receipt| receipt.game) == Some(game)
    });
    let stream = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    let receipt = stream.pulse_receipt.filter(|r| r.game == Some(game) && r.serial != 0 && r.observed_gain)?;
    Some(GamePlaybackHint {
        stream: stream.stream_id.parse().ok()?,
        sink: receipt.sink,
        serial: receipt.serial,
    })
}

/// Persistent user preferences for the Game Mode Audio UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioUiPrefs {
    pub ui_sounds_enabled: bool,
    pub auto_mute_on_unplug: bool,
    /// Maximum allowed output/stream volume percentage, clamped to `50..=150`.
    pub max_safe_volume_pct: u8,
}

impl Default for AudioUiPrefs {
    fn default() -> Self {
        Self {
            ui_sounds_enabled: true,
            auto_mute_on_unplug: true,
            max_safe_volume_pct: DEFAULT_SAFE_VOLUME_PCT,
        }
    }
}

impl AudioUiPrefs {
    /// Return a copy with `max_safe_volume_pct` clamped to `50..=150`.
    pub const fn sanitized(mut self) -> Self {
        self.max_safe_volume_pct = clamp_safe_volume_ceiling(self.max_safe_volume_pct);
        self
    }

    /// Serialize preferences to compact JSON after clamping invariants.
    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.sanitized())
    }

    /// Deserialize preferences from JSON and clamp `max_safe_volume_pct` to `50..=150`.
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        let parsed: Self = serde_json::from_str(raw)?;
        Ok(parsed.sanitized())
    }

    /// Resolve the default Aurora config path for `audio_prefs.json`.
    pub fn default_path() -> PathBuf {
        client::store::config_dir().join(AUDIO_PREFS_FILENAME)
    }

    /// Load and sanitize preferences from `path`, falling back to [`Self::default`].
    pub fn load_from_path(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| Self::from_json_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Load and sanitize preferences from [`Self::default_path`].
    pub fn load_from_disk() -> Self {
        Self::load_from_path(&Self::default_path())
    }
}

/// Mtime-aware cache for [`AudioUiPrefs`] used by `bp-sys-ctrl` so live volume
/// clamping and headphone-unplug protection track `audio_prefs.json` without
/// per-frame disk reads.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug)]
pub struct AudioPrefsCache {
    path: PathBuf,
    last_mtime: Option<SystemTime>,
    prefs: AudioUiPrefs,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl AudioPrefsCache {
    /// Create a cache backed by `path` and perform an initial load.
    pub fn new(path: PathBuf) -> Self {
        let last_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let prefs = AudioUiPrefs::load_from_path(&path);
        Self {
            path,
            last_mtime,
            prefs,
        }
    }

    /// Create a cache backed by [`AudioUiPrefs::default_path`].
    pub fn for_default_path() -> Self {
        Self::new(AudioUiPrefs::default_path())
    }

    /// Reload from disk only when the file's mtime changes (or file appears/disappears).
    pub fn refresh(&mut self) -> AudioUiPrefs {
        let current_mtime = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if current_mtime != self.last_mtime {
            self.last_mtime = current_mtime;
            self.prefs = AudioUiPrefs::load_from_path(&self.path);
        }
        self.prefs
    }

    /// Apply an explicit in-memory update (e.g. immediately after Settings saves prefs).
    pub fn set_override(&mut self, prefs: AudioUiPrefs) {
        self.prefs = prefs.sanitized();
        self.last_mtime = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
    }
}

/// Clamp a safe volume ceiling into `50..=150`.
pub const fn clamp_safe_volume_ceiling(ceiling_pct: u8) -> u8 {
    if ceiling_pct < MIN_SAFE_VOLUME_PCT {
        MIN_SAFE_VOLUME_PCT
    } else if ceiling_pct > MAX_SAFE_VOLUME_PCT {
        MAX_SAFE_VOLUME_PCT
    } else {
        ceiling_pct
    }
}

/// Clamp a volume or gain percentage into `0..=150`.
pub const fn clamp_volume_pct(pct: u16) -> u8 {
    if pct > MAX_VOLUME_PCT as u16 {
        MAX_VOLUME_PCT
    } else {
        pct as u8
    }
}

/// Clamp an output/stream volume percentage to `0..=min(ceiling, 150)`.
pub const fn clamp_volume_to_ceiling(pct: u16, max_safe_volume_pct: u8) -> u8 {
    let ceiling = clamp_safe_volume_ceiling(max_safe_volume_pct) as u16;
    if pct > ceiling {
        ceiling as u8
    } else {
        pct as u8
    }
}

// ---------------------------------------------------------------------------
// Read-only `wpctl status` parser
// ---------------------------------------------------------------------------

/// Parsed entry from a `wpctl status` Audio Sinks / Sources / Streams tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WpctlNodeEntry {
    pub id: String,
    pub friendly_name: String,
    pub volume_pct: Option<u8>,
    pub muted: bool,
    pub is_default: bool,
}

/// Parsed audio sections from `wpctl status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WpctlStatusSnapshot {
    pub sinks: Vec<WpctlNodeEntry>,
    pub sources: Vec<WpctlNodeEntry>,
    pub streams: Vec<WpctlNodeEntry>,
}


#[cfg(any(test, target_os = "linux"))]
impl WpctlStatusSnapshot {
    /// A single default source row must be role-unique. A torn graph
    /// cannot supply a selected numeric source even for a fallback read.
    pub(super) fn unique_default_source(&self) -> Option<&WpctlNodeEntry> {
        let mut starred = self.sources.iter().filter(|row| row.is_default);
        let row = starred.next()?;
        if starred.next().is_some() || !self.matches_route(true, &row.id, &row.friendly_name, true) {
            return None;
        }
        Some(row)
    }

    /// No status/empty status is not authority, but the independently
    /// bracketed concrete inspect can still prove identity as before.
    /// An actual conflicting or ambiguous status must never be ignored.
    pub(super) fn conflicts_with_default_source(&self, id: u32) -> bool {
        let same_id = |row: &&WpctlNodeEntry| row.id.parse::<u32>() == Ok(id);
        if self.sinks.iter().chain(&self.streams).any(|row| same_id(&row))
            || self.sources.iter().filter(same_id).take(2).count() > 1
        {
            return true;
        }
        self.sources.iter().any(|row| row.is_default)
            && self.unique_default_source().is_none_or(|row| row.id.parse::<u32>() != Ok(id))
    }

    /// A transient numeric id is valid only in the original role and with its observed name.
    pub(crate) fn matches_route(&self, source: bool, id: &str, name: &str, default: bool) -> bool {
        // The node number is transient across daemon restarts. A torn status
        // (one id in two roles, or two default stars) cannot attest a write.
        let Ok(node) = id.parse::<u32>() else { return false };
        if name.trim().is_empty() || node == u32::MAX || node.to_string() != id {
            return false;
        }
        let rows = if source { &self.sources } else { &self.sinks };
        let unique_id = self.sinks.iter().chain(&self.sources).chain(&self.streams)
            .filter(|row| row.id.parse::<u32>() == Ok(node)).take(2).count() == 1;
        unique_id && (!default || rows.iter().filter(|row| row.is_default).take(2).count() == 1)
            && rows.iter().any(|row| row.id == id && row.friendly_name == name && (!default || row.is_default))
    }
}
#[cfg(test)]
#[test]
fn route_receipt_rejects_reused_or_ambiguous_nodes() {
    let row = WpctlNodeEntry { id: "31".into(), friendly_name: "Headphones".into(), volume_pct: None,
        muted: false, is_default: false };
    let mut snap = WpctlStatusSnapshot { sinks: vec![row.clone()], ..Default::default() };
    assert!(snap.matches_route(false, "31", "Headphones", false));
    assert!(!snap.matches_route(false, "31", "Headphones", true));
    assert!(!snap.matches_route(true, "31", "Headphones", false));
    assert!(!snap.matches_route(false, "31", "HDMI", false));
    snap.sinks[0].is_default = true;
    assert!(snap.matches_route(false, "31", "Headphones", true));
    let mut alias = row.clone();
    alias.id = "031".into();
    snap.sources.push(alias);
    assert!(!snap.matches_route(false, "31", "Headphones", true));
    assert!(!snap.matches_route(true, "031", "Headphones", false));
    snap.sources.clear();
    snap.sinks.push(row);
    assert!(!snap.matches_route(false, "31", "Headphones", false));
}

/// Safely parse `wpctl status` output (Audio Sinks, Sources, and Streams).
///
/// Handles Unicode box-drawing characters (`│`, `├`, `└`, `─`), localized
/// device names, missing `[vol: ...]` blocks, and malformed lines without panicking.
#[cfg(any(test, target_os = "linux"))]
pub fn parse_wpctl_status(raw: &str) -> WpctlStatusSnapshot {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TopSection {
        None,
        Audio,
        Other,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AudioSubSection {
        None,
        Sinks,
        Sources,
        Streams,
        Other,
    }

    let mut snap = WpctlStatusSnapshot::default();
    let mut top = TopSection::None;
    let mut sub = AudioSubSection::None;

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Top-level section headers have no leading tree/whitespace characters.
        if !raw_line.starts_with(' ')
            && !raw_line.starts_with('\t')
            && !raw_line.starts_with('│')
            && !raw_line.starts_with('├')
            && !raw_line.starts_with('└')
        {
            if trimmed.eq_ignore_ascii_case("Audio") {
                top = TopSection::Audio;
                sub = AudioSubSection::None;
            } else if top == TopSection::Audio
                || trimmed.eq_ignore_ascii_case("Video")
                || trimmed.eq_ignore_ascii_case("Settings")
                || trimmed.eq_ignore_ascii_case("Clients")
            {
                top = TopSection::Other;
                sub = AudioSubSection::None;
            }
            continue;
        }

        if top != TopSection::Audio {
            continue;
        }

        let cleaned = strip_wpctl_tree_prefix(raw_line);
        if cleaned.is_empty() {
            continue;
        }

        if let Some(header) = cleaned.strip_suffix(':') {
            let header = header.trim();
            sub = if header.eq_ignore_ascii_case("Sinks") {
                AudioSubSection::Sinks
            } else if header.eq_ignore_ascii_case("Sources") {
                AudioSubSection::Sources
            } else if header.eq_ignore_ascii_case("Streams") {
                AudioSubSection::Streams
            } else {
                AudioSubSection::Other
            };
            continue;
        }

        if matches!(sub, AudioSubSection::Sinks | AudioSubSection::Sources | AudioSubSection::Streams) {
            // WirePlumber lists per-port stream links directly under Streams
            // (e.g. `90. output_FL > Built-in Audio:playback_FL [active]`).
            // Skip those link lines so only real audio streams are returned.
            if sub == AudioSubSection::Streams && is_wpctl_stream_link_line(cleaned) {
                continue;
            }
            if let Some(entry) = parse_wpctl_node_line(cleaned) {
                match sub {
                    AudioSubSection::Sinks => snap.sinks.push(entry),
                    AudioSubSection::Sources => snap.sources.push(entry),
                    AudioSubSection::Streams => snap.streams.push(entry),
                    AudioSubSection::None | AudioSubSection::Other => {}
                }
            }
        }
    }

    snap
}

#[cfg(any(test, target_os = "linux"))]
fn strip_wpctl_tree_prefix(line: &str) -> &str {
    line.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '│' | '├' | '└' | '─' | '|' | '+' | '`')
    })
    .trim()
}

#[cfg(any(test, target_os = "linux"))]
fn is_wpctl_stream_link_line(cleaned: &str) -> bool {
    let Some((_, after_dot)) = cleaned.split_once('.') else {
        return false;
    };
    after_dot.contains(" > ") || after_dot.contains(" < ")
}

#[cfg(any(test, target_os = "linux"))]
fn parse_wpctl_node_line(line: &str) -> Option<WpctlNodeEntry> {
    let (is_default, rest) = if let Some(after_star) = line.strip_prefix('*') {
        (true, after_star.trim_start())
    } else {
        (false, line)
    };

    let (id_part, after_dot) = rest.split_once('.')?;
    let id = id_part.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let after_dot = after_dot.trim();
    let (name_part, vol_pct, muted) = if let Some(vol_idx) = after_dot.rfind("[vol:") {
        let name = after_dot[..vol_idx].trim();
        let vol_block = after_dot[vol_idx + 5..].trim();
        let vol_inner = vol_block
            .split_once(']')
            .map_or(vol_block, |(inner, _)| inner)
            .trim();
        let (v, m) = parse_wpctl_vol_block(vol_inner);
        (name, v, m)
    } else {
        (after_dot, None, false)
    };

    if name_part.is_empty() {
        return None;
    }

    Some(WpctlNodeEntry {
        id: id.to_string(),
        friendly_name: name_part.to_string(),
        volume_pct: vol_pct,
        muted,
        is_default,
    })
}

#[cfg(any(test, target_os = "linux"))]
fn parse_wpctl_vol_block(inner: &str) -> (Option<u8>, bool) {
    let mut vol: Option<u8> = None;
    let mut muted = false;
    for raw_token in inner.split_whitespace() {
        let token = raw_token.trim_matches(|c| c == ',' || c == ';');
        if token.eq_ignore_ascii_case("MUTED") {
            muted = true;
        } else if vol.is_none()
            && let Ok(f) = token.parse::<f32>()
            && f.is_finite()
            && f >= 0.0
        {
            let pct = (f * 100.0).round();
            let clamped = if pct > MAX_VOLUME_PCT as f32 {
                MAX_VOLUME_PCT
            } else {
                pct as u8
            };
            vol = Some(clamped.max(u8::from(f > 0.0)));
        }
    }
    (vol, muted)
}

// ---------------------------------------------------------------------------
// Read-only `pactl list sink-inputs` parser
// ---------------------------------------------------------------------------

/// The ordered native Pulse gain vector from the same observation as the row.
/// It stays on the command path rather than changing public mixer or recording
/// receipts, and a malformed gain does not take away an observed mute.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct PulseChannelGains(Vec<(String, u32)>);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) struct PulseStreamSample {
    pub(in crate::bigpicture) streams: Vec<AppAudioStream>,
    pub(in crate::bigpicture) gains: std::collections::BTreeMap<String, PulseChannelGains>,
}

/// Parse `pactl list sink-inputs` output into per-app [`AppAudioStream`] entries.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub fn parse_pactl_list_sink_inputs(raw: &str) -> Vec<AppAudioStream> {
    parse_pulse_streams(raw, false).streams
}

/// The observed QAM path requires the complete gain shape before offering a
/// slider. The legacy parser's aggregate observation still serves recording.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn parse_pulse_stream_sample(raw: &str) -> PulseStreamSample {
    parse_pulse_streams(raw, true)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_pulse_streams(raw: &str, require_channels: bool) -> PulseStreamSample {
    // A repeated or malformed routing field does not constitute a receipt.
    fn observe<T: Copy + PartialEq>(field: &mut Option<Option<T>>, value: Option<T>) {
        *field = match *field {
            None => Some(value),
            Some(previous) if previous == value => Some(previous),
            Some(_) => Some(None),
        };
    }
    let mut streams = Vec::new();
    let mut gains = std::collections::BTreeMap::new();
    // Track every advertised identity, even from rows without usable levels.
    // The row ordinal distinguishes repeated properties from competing rows.
    let mut serial_rows = std::collections::HashMap::new();
    let mut duplicate_serials = std::collections::HashSet::new();
    let mut seen_indices = std::collections::HashSet::new();
    let mut duplicate_indices = std::collections::HashSet::new();
    let mut auxiliary = std::collections::BTreeMap::new();
    let input_index = |id: &str| id.parse::<u32>().ok().filter(|id| *id != u32::MAX);

    for block in split_pactl_blocks(raw, "Sink Input #") {
        let stream_id = block.header_id.trim();
        if stream_id.is_empty() || !stream_id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }

        if let Some(index) = input_index(stream_id)
            && !seen_indices.insert(index)
        {
            duplicate_indices.insert(index);
        }
        let row = streams.len();
        let mut muted = None;
        let mut client_pid = None;
        let mut secure_pid = None;
        let mut volume_fields = 0_u8;
        let mut channel_map = None;
        let mut channel_map_fields = 0_u8;
        let mut volume_buf = String::new();
        let mut in_volume = false;
        let mut app_name = String::new();
        let mut media_name = String::new();
        let mut binary_name = String::new();
        let mut app_id: Option<u32> = None;
        let mut sink = None;
        let mut serial = None;
        let mut explicit_game = None;
        let (mut portal, mut application) = (None, None);
        let mut in_properties = false;
        let (mut node_name, mut node_group) = (None, None);

        for line in block.body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                in_volume = false;
                continue;
            }
            if in_volume {
                if is_pactl_volume_continuation(line, trimmed) {
                    volume_buf.push(' ');
                    volume_buf.push_str(trimmed);
                    continue;
                }
                in_volume = false;
            }
            if trimmed == "Properties:" {
                in_properties = true;
                continue;
            }
            if in_properties {
                if let Some((k, v)) = parse_pactl_property_line(trimmed) {
                    match k {
                        "application.name" => app_name = v.to_string(),
                        "media.name" => media_name = v.to_string(),
                        "node.name" => observe(&mut node_name, Some(v)),
                        "node.group" => observe(&mut node_group, Some(v)),
                        "application.process.binary" => binary_name = v.to_string(),
                        "application.process.id" => {
                            observe(&mut client_pid, v.parse::<u32>().ok().filter(|id| *id > 0));
                        }
                        "pipewire.sec.pid" => {
                            observe(&mut secure_pid, v.parse::<u32>().ok().filter(|id| *id > 0));
                        }
                        "object.serial" => {
                            let declared = v.parse::<u64>().ok().filter(|id| *id != 0);
                            if let Some(id) = declared
                                && *serial_rows.entry(id).or_insert(row) != row
                            {
                                duplicate_serials.insert(id);
                            }
                            observe(&mut serial, declared);
                        }
                        "steam.app_id" | "SteamAppId" | "application.steam_app_id" => {
                            let game = v.trim().parse::<u32>().ok().filter(|id| *id != 0);
                            observe(&mut explicit_game, game);
                            if game.is_some() {
                                app_id = game;
                            }
                        }
                        "pipewire.access.portal.app_id" | "application.id" => {
                            // Keep the exact, independent namespaces, even when neither
                            // is a Steam number. A blank value denotes no advertised ID.
                            let field = if k == "application.id" { &mut application } else { &mut portal };
                            observe(field, (!v.chars().any(char::is_control)).then_some(v));
                            if app_id.is_none() { app_id = extract_steam_app_id_hint(v); }
                        }
                        "application.process.arg0" => {
                            if app_id.is_none() {
                                app_id = extract_steam_app_id_hint(v);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                if !line.starts_with("\t\t") && !line.starts_with("        ") {
                    in_properties = false;
                }
            }

            if let Some(val) = trimmed.strip_prefix("Sink:") {
                observe(&mut sink, val.trim().parse::<u32>().ok().filter(|id| *id != u32::MAX));
            } else if let Some(val) = trimmed.strip_prefix("Mute:") {
                observe(&mut muted, match val.trim() {
                    "yes" => Some(true),
                    "no" => Some(false),
                    _ => None,
                });
            } else if let Some(val) = trimmed.strip_prefix("Channel Map:") {
                channel_map_fields = channel_map_fields.saturating_add(1);
                channel_map = Some(val);
            } else if let Some(val) = trimmed.strip_prefix("Volume:") {
                volume_fields = volume_fields.saturating_add(1);
                volume_buf.clear();
                volume_buf.push_str(val);
                in_volume = true;
            }
        }
        // Internal mono playback is a routing stage, not a game or an
        // independently mutable application. Keep its identity claims for
        // ambiguity accounting even though it can never publish controls.
        let internal = mono::auxiliary_outlet(node_name.flatten(), node_group.flatten());
        // An invalid/conflicting process claim may keep a row in the inventory,
        // but its levels cannot be published as evidence for an app.
        let level_identity_ok = !internal
            // A torn name/group can conceal an internal routing outlet. Keep
            // its index/PID/game as competition, but publish no editable level.
            && node_name != Some(None) && node_group != Some(None)
            // A conflicting or malformed game claim is not an untagged track.
            // Keep its label and competition evidence, but no gain/mute proof.
            && explicit_game != Some(None)
            && portal != Some(None) && application != Some(None)
            && secure_pid != Some(None)
            && (secure_pid.is_some() || client_pid != Some(None));
        let observed_mute = level_identity_ok.then_some(muted.flatten()).flatten();
        let mut observed_volume = (level_identity_ok && volume_fields == 1
            && volume_buf.split(|c: char| c.is_whitespace() || c == ',' || c == '/')
                .filter_map(|token| token.strip_suffix('%'))
                .all(|pct| pct.parse::<u32>().is_ok()))
            .then(|| parse_pactl_volume_pct(&volume_buf))
            .flatten();
        let mut channel_layout = None;
        if require_channels && observed_volume.is_some() {
            if let Some(channels) = (channel_map_fields <= 1)
                .then(|| PulseChannelGains::parse(&volume_buf, channel_map))
                .flatten()
            {
                observed_volume = Some(channels.mean_percentage());
                // Retain the actual validated names and order, not a mean
                // gain or the raw channel-map claim. A new shape on the
                // same native route still needs a fresh gesture.
                channel_layout = Some(channels.0.iter().map(|(name, _)| name.clone()).collect());
                gains.insert(stream_id.to_owned(), channels);
            } else {
                observed_volume = None;
            }
        }

        if app_id.is_none() {
            app_id = extract_steam_app_id_hint(&app_name)
                .or_else(|| extract_steam_app_id_hint(&media_name))
                .or_else(|| extract_steam_app_id_hint(&binary_name));
        }

        let resolved_name = first_non_empty(&[&app_name, &media_name, &binary_name, "Unknown App"]);
        let trusted_pid = secure_pid.map(|pid| pid.unwrap_or(0));
        if internal {
            auxiliary.insert(row, trusted_pid.or_else(|| client_pid.flatten()));
        }
        streams.push(AppAudioStream {
            stream_id: stream_id.to_string(),
            app_name: resolved_name.to_string(),
            binary_name,
            app_identity: PulseAppIdentity {
                portal: portal.flatten().filter(|v| !v.is_empty()).map(str::to_owned),
                application: application.flatten().filter(|v| !v.is_empty()).map(str::to_owned),
                channel_layout,
            },
            app_id,
            secure_pid: trusted_pid,
            pulse_receipt: sink.flatten().zip(serial.flatten())
                .map(|(sink, serial)| PulseStreamReceipt {
                    sink,
                    serial,
                    game: explicit_game.flatten(),
                    process_pid: secure_pid.unwrap_or_else(|| client_pid.flatten()),
                    secure_pid: trusted_pid.filter(|pid| *pid != 0),
                    observed_gain: observed_volume.is_some(),
                    observed_mute,
                    track_owner: None,
                }),
            // Keep the legacy data shape for existing consumers; native
            // mixers never read this fallback as an observed percentage.
            volume_pct: observed_volume.unwrap_or(100),
            muted: muted.flatten().unwrap_or(false),
        });
    }

    for stream in &mut streams {
        let id = stream.stream_id.as_str();
        let ambiguous_index = input_index(id).is_none_or(|index| duplicate_indices.contains(&index))
            || (id.len() > 1 && id.starts_with('0'));
        if ambiguous_index
            || stream
                .pulse_receipt
                .is_none_or(|receipt| duplicate_serials.contains(&receipt.serial))
        {
            // Keep display/PID/game hints as competitors, but never publish a
            // native gain vector or readback receipt for an ambiguous target.
            stream.pulse_receipt = None;
            stream.app_identity.channel_layout = None;
            gains.remove(id);
        }
    }
    if !auxiliary.is_empty() {
        // Dropping a normal loopback is presentation-only. Never make a
        // game/PID candidate newly unique by omitting a competing row; keep
        // ambiguous entries inert. Index/serial conflicts were handled above.
        let other_pids: std::collections::BTreeSet<_> = streams.iter().enumerate()
            .filter(|(i, _)| !auxiliary.contains_key(i))
            .filter_map(|(_, s)| s.secure_pid.or_else(|| s.pulse_receipt?.process_pid))
            .collect();
        let mut i = 0;
        streams.retain(|s| {
            let keep = auxiliary.get(&i).is_none_or(|pid| s.app_id.is_some()
                || s.secure_pid == Some(0) || pid.is_some_and(|pid| other_pids.contains(&pid)));
            i += 1;
            keep
        });
    }
    PulseStreamSample { streams, gains }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PulseChannelGains {
    const NORMAL: u64 = 0x1_0000; // PA_VOLUME_NORM
    const MAX_CHANNELS: usize = 32; // PA_CHANNELS_MAX

    fn parse(volume: &str, channel_map: Option<&str>) -> Option<Self> {
        let mut channels: Vec<(String, u32)> = Vec::new();
        for item in volume.split(',') {
            let (name, values) = item.trim().split_once(':')?;
            let name = name.trim();
            if channels.len() == Self::MAX_CHANNELS
                || name.is_empty()
                || name.len() > 32
                || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || channels.iter().any(|(prior, _)| prior == name)
            {
                return None;
            }
            let (native, display) = values.split_once('/')?;
            let (percent, units) = display.split_once('/')?;
            let native = native.trim().parse::<u32>().ok()?;
            let percent = percent.trim().strip_suffix('%')?.parse::<u32>().ok()?;
            if native > u32::MAX / 2
                || units.trim().is_empty()
                || u64::from(percent).abs_diff((u64::from(native) * 100 + Self::NORMAL / 2) / Self::NORMAL) > 1
            {
                return None;
            }
            channels.push((name.to_owned(), native));
        }
        if let Some(channel_map) = channel_map {
            if !channel_map.split(',').map(str::trim).eq(channels.iter().map(|(name, _)| name.as_str())) {
                return None;
            }
        } else if !matches!(channels.as_slice(), [(name, _)] if name == "mono") {
            // A partial listing must not turn a stereo side into a one-arg
            // command, which pactl would expand to *all* channels.
            return None;
        }
        Some(Self(channels))
    }

    /// The slider reads the validated native vector. pactl rounds each printed
    /// channel percentage, so averaging those labels can round a second time.
    fn mean_percentage(&self) -> u8 {
        let total = self.0.iter().map(|(_, value)| u64::from(*value)).sum::<u64>();
        let scale = Self::NORMAL * self.0.len() as u64; // parse requires at least one channel.
        let percent = (total * 100 + scale / 2) / scale;
        (percent.min(u64::from(MAX_VOLUME_PCT)) as u8).max(u8::from(total != 0))
    }

    /// Apply a common gain multiplier in the original channel-map order, never
    /// a scalar that flattens balance. The aggregate slider requests a mean
    /// but the loudest channel sets the bound; the readback owns the displayed
    /// mean if the cap prevents reaching the exact requested value.
    pub(in crate::bigpicture) fn command(
        &self,
        stream_id: &str,
        requested: u8,
        ceiling: u8,
    ) -> Option<(ArgvCommand, Self)> {
        let id = validate_stream_id(stream_id).ok()?;
        let target = u64::from(clamp_volume_to_ceiling(requested.into(), ceiling));
        let ceiling = u64::from(clamp_safe_volume_ceiling(ceiling)) * Self::NORMAL / 100;
        let mean = ((target * Self::NORMAL + 50) / 100).min(ceiling);
        let sum = self.0.iter().map(|(_, v)| u64::from(*v)).sum::<u64>();
        let peak = self.0.iter().map(|(_, v)| u64::from(*v)).max()?;
        let total = mean * self.0.len() as u64;
        let (num, den) = if total * peak > ceiling * sum { (ceiling, peak) } else { (total, sum) };
        let expected = Self(self.0.iter().map(|(name, value)| {
            // All channels were genuinely silent, so there is no observed
            // balance to scale. Start equal instead of guessing a prior mix.
            let value = if den == 0 { mean } else { (u64::from(*value) * num + den / 2) / den };
            (name.clone(), value as u32)
        }).collect());
        let mut args = vec!["set-sink-input-volume".into(), id.into()];
        args.extend(expected.0.iter().map(|(_, native)| native.to_string()));
        Some((ArgvCommand { program: "pactl".into(), args }, expected))
    }
}

#[cfg(any(test, target_os = "linux"))]
struct PactlBlock<'a> {
    header_id: &'a str,
    body: &'a str,
}

#[cfg(any(test, target_os = "linux"))]
fn split_pactl_blocks<'a>(raw: &'a str, prefix: &str) -> Vec<PactlBlock<'a>> {
    let mut starts: Vec<(usize, &'a str, usize)> = Vec::new();
    let mut offset = 0usize;

    for line in raw.split_inclusive('\n') {
        let line_no_nl = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = line_no_nl.strip_prefix(prefix) {
            let header_id = rest.trim();
            let body_start = offset + line.len();
            starts.push((offset, header_id, body_start));
        }
        offset += line.len();
    }

    let mut blocks = Vec::with_capacity(starts.len());
    for (idx, &(_, header_id, body_start)) in starts.iter().enumerate() {
        let body_end = starts.get(idx + 1).map_or(raw.len(), |next| next.0);
        let body = if body_start <= body_end && body_end <= raw.len() {
            &raw[body_start..body_end]
        } else {
            ""
        };
        blocks.push(PactlBlock { header_id, body });
    }
    blocks
}

#[cfg(any(test, target_os = "linux"))]
fn parse_pactl_property_line(trimmed: &str) -> Option<(&str, &str)> {
    let (key, val) = trimmed.split_once('=')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let val = val.trim();
    let unquoted = val
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(val);
    Some((key, unquoted))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_pactl_bool(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "yes" | "true" | "1" | "muted"
    )
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn is_pactl_volume_continuation(raw_line: &str, trimmed: &str) -> bool {
    (raw_line.starts_with("\t\t") || raw_line.starts_with("\t ") || raw_line.starts_with("        "))
        && trimmed.contains('%')
        && !trimmed.starts_with("balance ")
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_pactl_volume_pct(val: &str) -> Option<u8> {
    let mut sum: u32 = 0;
    let mut count: u32 = 0;

    for token in val.split(|c: char| c.is_whitespace() || c == ',' || c == '/') {
        if let Some(num_str) = token.strip_suffix('%')
            && let Ok(pct) = num_str.trim().parse::<u32>()
        {
            sum = sum.saturating_add(pct.min(u32::from(MAX_VOLUME_PCT)));
            count += 1;
        }
    }

    if count == 0 {
        return None;
    }
    let avg = (u64::from(sum) + u64::from(count) / 2) / u64::from(count);
    // A quiet but live multichannel stream is distinct from true silence.
    Some(clamp_volume_pct(avg as u16).max(u8::from(sum != 0)))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn first_non_empty<'a>(candidates: &[&'a str]) -> &'a str {
    candidates
        .iter()
        .copied()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn extract_steam_app_id_hint(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    for marker in [
        "steam_app_",
        "steamappid=",
        "steam_app_id=",
        "compatdata/",
        "compatdata\\",
        "appid=",
    ] {
        if let Some(idx) = lower.find(marker) {
            let tail = &lower[idx + marker.len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u32>()
                && id > 0
            {
                return Some(id);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Validated safe command builders (argv-only, never shell interpolation)
// ---------------------------------------------------------------------------

/// Structured process invocation (`program` + discrete `args`), avoiding any shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgvCommand {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub program: String,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub args: Vec<String>,
}

/// Validation errors returned by audio command builders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCommandError {
    EmptyTargetId,
    InvalidTargetId,
    InvalidStreamId,
}

impl fmt::Display for AudioCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTargetId => f.write_str("audio target ID must not be empty"),
            Self::InvalidTargetId => f.write_str("audio target ID contains disallowed characters"),
            Self::InvalidStreamId => f.write_str("audio stream ID must be a non-empty unsigned integer"),
        }
    }
}

impl std::error::Error for AudioCommandError {}

fn validate_audio_target_id(id: &str) -> Result<&str, AudioCommandError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(AudioCommandError::EmptyTargetId);
    }
    if trimmed != id || trimmed.len() > MAX_AUDIO_ID_LEN || trimmed.starts_with('-') {
        return Err(AudioCommandError::InvalidTargetId);
    }
    let valid = trimmed.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/' | b'@')
    });
    if !valid {
        return Err(AudioCommandError::InvalidTargetId);
    }
    Ok(trimmed)
}

fn validate_stream_id(stream_id: &str) -> Result<&str, AudioCommandError> {
    if stream_id.is_empty() || !stream_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AudioCommandError::InvalidStreamId);
    }
    Ok(stream_id)
}

/// Build a safe argv command to switch the default audio output sink.
pub fn set_default_sink(sink_id: &str) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(sink_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-default-sink".into(), id.into()],
    })
}

/// Build a safe argv command to switch the default audio capture source (microphone).
pub fn set_default_source(source_id: &str) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(source_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-default-source".into(), id.into()],
    })
}

/// Build a safe argv command to mute or unmute a per-app playback stream.
pub fn set_stream_mute(stream_id: &str, muted: bool) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_stream_id(stream_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-sink-input-mute".into(),
            id.into(),
            if muted { "1" } else { "0" }.into(),
        ],
    })
}

/// Build a safe argv command to mute or unmute a sink.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub fn set_sink_mute(sink_id: &str, muted: bool) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(sink_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-sink-mute".into(),
            id.into(),
            if muted { "1" } else { "0" }.into(),
        ],
    })
}

/// Build a safe argv command to mute or unmute a capture source (microphone).
pub fn set_source_mute(source_id: &str, muted: bool) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(source_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-source-mute".into(),
            id.into(),
            if muted { "1" } else { "0" }.into(),
        ],
    })
}

/// Build a safe argv command to set microphone/source gain clamped to `0..=150%`.
pub fn set_source_gain_clamped(
    source_id: &str,
    gain_pct: u16,
) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(source_id)?;
    let clamped = clamp_volume_pct(gain_pct);
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-source-volume".into(), id.into(), format!("{clamped}%")],
    })
}

/// Parse `pactl list cards` output for Bluetooth (`bluez_card.*`) audio cards,
/// extracting the negotiated codec (`SBC`/`AAC`/`aptX`/`LDAC`) and selectable
/// `A2DP` / `HFP/HSP` profiles.
#[cfg(any(test, target_os = "linux"))]
pub fn parse_pactl_list_cards_bluetooth(raw: &str) -> Vec<BluetoothAudioCardInfo> {
    let mut cards = Vec::new();
    for block in split_pactl_blocks(raw, "Card #") {
        let card_idx = block.header_id.trim();
        if card_idx.is_empty() || !card_idx.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut card_name = String::new();
        let mut device_name = String::new();
        let mut alias = String::new();
        let mut active_profile = String::new();
        let mut prop_codec = String::new();
        let mut profiles: Vec<BluetoothAudioCardProfileOption> = Vec::new();
        let mut in_properties = false;
        let mut in_profiles = false;

        for line in block.body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                in_properties = false;
                in_profiles = false;
                continue;
            }
            if trimmed == "Properties:" {
                in_properties = true;
                in_profiles = false;
                continue;
            }
            if trimmed == "Profiles:" {
                in_profiles = true;
                in_properties = false;
                continue;
            }
            if trimmed == "Ports:" || trimmed.starts_with("Active Profile:") {
                in_profiles = false;
                in_properties = false;
            }
            if let Some(val) = trimmed.strip_prefix("Name:") {
                card_name = val.trim().to_owned();
                continue;
            }
            if let Some(val) = trimmed.strip_prefix("Active Profile:") {
                active_profile = val.trim().to_owned();
                continue;
            }
            if in_properties {
                if let Some((k, v)) = parse_pactl_property_line(trimmed) {
                    match k {
                        "device.description" => device_name = v.to_owned(),
                        "api.bluez5.alias" | "device.alias" => alias = v.to_owned(),
                        "api.bluez5.codec" => prop_codec = v.to_owned(),
                        _ => {}
                    }
                    continue;
                }
                if !line.starts_with("\t\t") && !line.starts_with("        ") {
                    in_properties = false;
                }
            }
            if in_profiles {
                if let Some((prof_name, desc_part)) = trimmed.split_once(':') {
                    let pname = prof_name.trim();
                    if pname.is_empty() || pname.contains(' ') {
                        continue;
                    }
                    let low = pname.to_ascii_lowercase();
                    let is_a2dp = low.contains("a2dp");
                    let is_headset = low.contains("headset") || low.contains("hfp") || low.contains("hsp");
                    if !is_a2dp && !is_headset {
                        continue;
                    }
                    let available = !desc_part.to_ascii_lowercase().contains("available: no");
                    let description = desc_part
                        .split("(sinks:")
                        .next()
                        .unwrap_or(desc_part)
                        .trim()
                        .to_owned();
                    profiles.push(BluetoothAudioCardProfileOption {
                        name: pname.to_owned(),
                        description,
                        available,
                        is_a2dp,
                        is_headset,
                    });
                }
            }
        }

        if !card_name.starts_with("bluez_card.") {
            continue;
        }
        let resolved_name = if !alias.trim().is_empty() {
            alias
        } else if !device_name.trim().is_empty() {
            device_name
        } else {
            card_name.clone()
        };
        let active_codec = if !prop_codec.is_empty() {
            BluetoothAudioCodec::parse(&prop_codec)
        } else {
            BluetoothAudioCodec::parse(&active_profile)
        };
        profiles.retain(|p| p.available || p.name == active_profile);
        profiles.sort_by_key(|p| (!p.is_a2dp, p.is_headset));
        cards.push(BluetoothAudioCardInfo {
            card_name,
            device_name: resolved_name,
            active_profile,
            active_codec,
            profiles,
        });
    }
    cards
}

/// Build a safe argv command to switch a Bluetooth audio card profile (`A2DP` / `HFP`).
pub fn set_card_profile(
    card_name: &str,
    profile_name: &str,
) -> Result<ArgvCommand, AudioCommandError> {
    let card = validate_audio_target_id(card_name)?;
    let profile = validate_audio_target_id(profile_name)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-card-profile".into(), card.into(), profile.into()],
    })
}

/// Build a safe argv command to set per-app playback stream volume clamped to
/// `0..=max_safe_volume_pct` (and <= 150%).
pub fn set_stream_volume_clamped(
    stream_id: &str,
    volume_pct: u16,
    max_safe_volume_pct: u8,
) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_stream_id(stream_id)?;
    let clamped = clamp_volume_to_ceiling(volume_pct, max_safe_volume_pct);
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-sink-input-volume".into(),
            id.into(),
            format!("{clamped}%"),
        ],
    })
}

// ---------------------------------------------------------------------------
// Headphone-unplug auto-mute state machine
// ---------------------------------------------------------------------------

/// Automatic transitions must not inherit an explicit volume boost intended for
/// a different endpoint. The configured ceiling can reduce, but not lift, this cap.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture::system) fn hotplug_volume(pct: u16, user_ceiling: u8) -> u8 {
    clamp_volume_to_ceiling(pct, user_ceiling.min(DEFAULT_SAFE_VOLUME_PCT))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture::system) const USB_WITNESS_MARKER: &str = "\x1fusb-witness:";

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture::system) fn usb_physical_witness(key: &str) -> Option<&str> {
    let (_, witness) = key.split_once(USB_WITNESS_MARKER)?;
    (!witness.is_empty() && !witness.chars().any(char::is_control)).then_some(witness)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture::system) fn same_returned_output(
    previous: &AudioOutputDevice,
    new: &AudioOutputDevice,
    old_key: &str,
    new_key: &str,
) -> bool {
    if previous.device_kind != new.device_kind
        || previous.id != new.id
        || old_key.is_empty()
        || new_key.is_empty()
    {
        return false;
    }
    if old_key == new_key {
        return true;
    }
    // Pulse can allocate a new index on physical reconnect. Bluetooth uses a
    // device-specific sink name, whereas USB/Wired sinks can reuse the same
    // Pulse name across different units of the same model and therefore
    // require matching, verified physical hardware witness tokens.
    match new.device_kind {
        AudioDeviceKind::BluetoothA2dp | AudioDeviceKind::BluetoothHandsfree => {
            new.id.starts_with("bluez_output.") || new.id.starts_with("bluez_sink.")
        }
        AudioDeviceKind::UsbAudio | AudioDeviceKind::WiredHeadphones => {
            new.id.starts_with("alsa_output.usb-")
                && usb_physical_witness(old_key)
                    .zip(usb_physical_witness(new_key))
                    .is_some_and(|(a, b)| a == b)
        }
        _ => false,
    }
}

/// Only a witnessed disappearance followed by a unique reappearance may
/// request a route switch. A normal inventory read must never switch output.
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
#[derive(Clone,Debug,Default,PartialEq,Eq)]
struct ReturnEdge { absent:bool, submitted:bool }
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl ReturnEdge {
    fn observe(&mut self, present: Option<bool>, permitted: bool) -> bool {
        match present {
            Some(false) => {
                self.absent = true;
                self.submitted = false;
                false
            }
            Some(true) => self.absent && !self.submitted && permitted,
            None => false,
        }
    }
}

/// Replug restoration is one-shot and bound to the personal endpoint observed
/// before the fallback. Never infer a user's mute preference from the speakers.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture::system) struct ReplugPlan {
    pub personal_key: String,
    pub speaker_key: String,
    pub previous: AudioOutputDevice,
    pub observed: AudioOutputDevice,
    pub write_epoch: u64,
    pub protected: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ReplugPlan {
    /// A protected, still-muted port may recover its original safe level before
    /// unmuting. An already audible or independent device is only ever lowered.
    pub fn levels(&self, ceiling: u8, same_sink: bool, auto_mute: bool) -> (Option<u8>, bool) {
        let unmute = auto_mute && self.protected && same_sink && !self.previous.muted && self.observed.muted;
        let requested = if unmute { self.previous.volume_pct } else { self.observed.volume_pct };
        let safe = hotplug_volume(u16::from(requested), ceiling);
        ((safe != self.observed.volume_pct).then_some(safe), unmute)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fallback {
    personal: AudioOutputDevice,
    personal_key: String,
    speaker_key: String,
    epoch: u64,
    requested_mute: bool,
    edge: ReturnEdge,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
pub(in crate::bigpicture::system) enum HotplugWork {
    Speakers { key: String, observed: AudioOutputDevice, epoch: u64, mute: bool },
    Personal(ReplugPlan),
    Return { previous: AudioOutputDevice, personal_key: String, speaker_key: String, epoch: u64 },
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug)]
enum HotplugAction { Mute(ArgvCommand), Restore(ReplugPlan) }

/// A witnessed replug may restore volume and undo only that guard's own
/// shared-port mute. The legacy caller is a fallback if the worker is busy.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeadphoneUnplugGuard {
    personal: Option<(AudioOutputDevice, String)>,
    // The shared worker may be busy. Only this observation may hand its cap to Controls.
    pub(super) speaker_needs_cap: bool,
    fallback: Option<Fallback>,
    // Hold a busy-worker retry only within the original observation's grace.
    // The instant is the first observation, not the last retry.
    pending_restore: Option<(std::time::Instant, ReplugPlan)>,
    lifetime: std::sync::Arc<()>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl HeadphoneUnplugGuard {
    const RESTORE_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

    /// Observe the currently active default output device.
    ///
    /// Returns `Some(ArgvCommand)` to mute built-in speakers when:
    /// 1. `auto_mute_on_unplug` is `true`,
    /// 2. the previous active output was personal audio
    ///    ([`AudioDeviceKind::WiredHeadphones`], [`AudioDeviceKind::BluetoothA2dp`],
    ///    [`AudioDeviceKind::BluetoothHandsfree`], or [`AudioDeviceKind::UsbAudio`]),
    /// 3. the new active output is [`AudioDeviceKind::BuiltInSpeakers`], and
    /// 4. the new output is not already muted.
    pub fn observe_active_output(
        &mut self,
        current: Option<&AudioOutputDevice>,
        auto_mute_on_unplug: bool,
    ) -> Option<ArgvCommand> {
        self.speaker_needs_cap = false;
        let Some(output) = current else {
            // An unknown default breaks the route lease. Keep the last
            // personal device for speaker protection, never to replay a restore.
            self.pending_restore = None;
            self.fallback = None;
            self.lifetime = std::sync::Arc::new(());
            return None;
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        let (key, epoch) = Self::host_witness(output);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
        let (key, epoch) = (output.id.clone(), 0);
        let now = std::time::Instant::now();
        let retry = self.take_pending_restore(output, &key, epoch, now);
        let was_personal = self.personal.is_some();
        let (action, observed_at) = match (self.transition(output, &key, epoch, auto_mute_on_unplug), retry) {
            (Some(action), _) => (Some(action), now),
            (None, Some((observed_at, plan))) => (Some(HotplugAction::Restore(plan)), observed_at),
            (None, None) => (None, now),
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        if let Some(old)=self.fallback.as_mut() && output.device_kind==AudioDeviceKind::BuiltInSpeakers {
            let presence=Self::return_presence(output,&old.personal,&old.personal_key,epoch);
            let permitted=auto_mute_on_unplug && old.requested_mute && output.muted && old.speaker_key==key
                && epoch==old.epoch.wrapping_add(1);
            if old.edge.observe(presence,permitted) {
                old.edge.submitted=Self::queue_hotplug(HotplugWork::Return {previous:old.personal.clone(),
                    personal_key:old.personal_key.clone(),speaker_key:key.clone(),epoch},
                    std::sync::Arc::downgrade(&self.lifetime));
            }
        }
        if action.is_none() && was_personal && self.fallback.is_some()
            && output.device_kind == AudioDeviceKind::BuiltInSpeakers {
            // Turning off auto-mute does not disable the separate ceiling.
            #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
            if Self::queue_hotplug(HotplugWork::Speakers { key, observed: output.clone(), epoch, mute: false },
                std::sync::Arc::downgrade(&self.lifetime)) { return None; }
            self.speaker_needs_cap = true;
            return None;
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
        let _ = (was_personal, observed_at);
        match action? {
            HotplugAction::Mute(command) => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
                if Self::queue_hotplug(HotplugWork::Speakers { key, observed: output.clone(), epoch, mute: true },
                    std::sync::Arc::downgrade(&self.lifetime))
                { return None; } // Typed job owns this mute; never send it a second time.
                self.speaker_needs_cap = true;
                Some(command) // Existing speaker-mute queue remains the fail-safe.
            }
            HotplugAction::Restore(plan) => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
                if !Self::queue_hotplug(HotplugWork::Personal(plan.clone()), std::sync::Arc::downgrade(&self.lifetime)) {
                    self.pending_restore = Some((observed_at, plan));
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
                let _ = plan;
                None // The legacy caller treats Some as "queue speaker mute", never as unmute.
            }
        }
    }

    fn take_pending_restore(&mut self, output: &AudioOutputDevice, key: &str, epoch: u64,
        now: std::time::Instant) -> Option<(std::time::Instant, ReplugPlan)> {
        self.pending_restore.take().filter(|(observed_at, plan)| {
            now.checked_duration_since(*observed_at).is_some_and(|age| age < Self::RESTORE_GRACE)
                && output.is_default && !key.is_empty() && plan.personal_key == key
                && plan.write_epoch == epoch && &plan.observed == output
        })
    }

    fn transition(&mut self, output: &AudioOutputDevice, key: &str, epoch: u64, enabled: bool) -> Option<HotplugAction> {
        if !output.is_default || key.is_empty() {
            self.reset();
            return None;
        }
        // HDMI is external but not personal: protect the next speaker level
        // without requesting headphone auto-mute or automatic HDMI restoration.
        if output.device_kind == AudioDeviceKind::HdmiDisplayPort {
            self.reset();
            self.personal = Some((output.clone(), key.to_owned()));
            return None;
        }
        if output.device_kind.protects_speaker_fallback() {
            let fallback = self.fallback.take();
            if self.personal.as_ref().is_none_or(|(_, old)| old != key)
                && fallback.as_ref().is_none_or(|old| old.personal_key != key) {
                self.lifetime = std::sync::Arc::new(());
            }
            self.personal = Some((output.clone(), key.to_owned()));
            let old = fallback?;
            // Unrelated devices or intervening host/user writes invalidate recovery.
            let one_policy_write = epoch == old.epoch.wrapping_add(1);
            let returned_by_guard=old.edge.submitted && epoch==old.epoch.wrapping_add(2);
            let protected = old.requested_mute && (one_policy_write || returned_by_guard);
            if !same_returned_output(&old.personal, output, &old.personal_key, key)
                || (old.epoch != epoch && !one_policy_write && !returned_by_guard)
            { return None; }
            return Some(HotplugAction::Restore(ReplugPlan {
                personal_key: key.to_owned(), speaker_key: old.speaker_key, previous: old.personal,
                observed: output.clone(), write_epoch: epoch, protected: protected && enabled,
            }));
        }
        if output.device_kind != AudioDeviceKind::BuiltInSpeakers {
            self.reset();
            return None;
        }
        if let Some((personal, personal_key)) = self.personal.take() {
            self.lifetime = std::sync::Arc::new(());
            let mute = (enabled && personal.device_kind.protects_speaker_fallback() && !output.muted).then(|| set_sink_mute(&output.id, true).ok()).flatten();
            self.fallback = Some(Fallback { personal, personal_key, speaker_key: key.to_owned(),
                epoch, requested_mute: mute.is_some(), edge: ReturnEdge::default() });
            return mute.map(HotplugAction::Mute);
        }
        if self.fallback.as_ref().is_some_and(|old| old.speaker_key != key) { self.reset(); }
        None
    }

    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    pub(in crate::bigpicture::system) fn test_observe_with_witness(
        &mut self,
        output: &AudioOutputDevice,
        key: &str,
        epoch: u64,
        auto_mute_on_unplug: bool,
        return_presence: Option<bool>,
    ) -> (bool, Option<ReplugPlan>, bool) {
        let action = self.transition(output, key, epoch, auto_mute_on_unplug);
        let mut wants_return = false;
        if let Some(old) = self.fallback.as_mut()
            && output.device_kind == AudioDeviceKind::BuiltInSpeakers
        {
            let permitted = auto_mute_on_unplug
                && old.requested_mute
                && output.muted
                && old.speaker_key == key
                && epoch == old.epoch.wrapping_add(1);
            if old.edge.observe(return_presence, permitted) {
                old.edge.submitted = true;
                wants_return = true;
            }
        }
        match action {
            Some(HotplugAction::Mute(_)) => (true, None, wants_return),
            Some(HotplugAction::Restore(plan)) => (false, Some(plan), wants_return),
            None => (false, None, wants_return),
        }
    }

    /// Reset tracked output history (e.g. after system resume or session reset).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wpctl_status_skips_stream_port_links_and_stops_at_clients() {
        let sample = r#"
PipeWire 'pipewire-0' [1.2.0, odin@odin3]

Audio
 ├─ Sinks:
 │  *   46. Built-in Audio Stereo              [vol: 0.72, MUTED] [active]
 │      52. 索尼 WH-1000XM5                     [vol: 1.35]
 │      59. Overboosted Test Sink               [vol: 2.10]
 │
 ├─ Sources:
 │  *   48. Built-in Mic                       [vol: 0.85]
 │
 └─ Streams:
        88. Hades II                           [vol: 0.90] [active]
             90. output_FL       > Built-in Audio:playback_FL  [active]
             91. output_FR       > Built-in Audio:playback_FR  [active]
        95. Discord
             96. input_FL        < Built-in Mic:capture_FL     [init]

Clients
 ├─ 101. WirePlumber
 └─ 102. pipewire-pulse
"#;

        let snap = parse_wpctl_status(sample);
        assert_eq!(snap.sinks.len(), 3);
        assert_eq!(snap.sinks[0].volume_pct, Some(72));
        assert!(snap.sinks[0].muted);
        assert!(snap.sinks[0].is_default);
        assert_eq!(snap.sinks[2].volume_pct, Some(MAX_VOLUME_PCT));
        assert_eq!(snap.sources.len(), 1);
        assert_eq!(snap.sources[0].id, "48");

        assert_eq!(snap.streams.len(), 2);
        assert_eq!(snap.streams[0].id, "88");
        assert_eq!(snap.streams[0].friendly_name, "Hades II");
        assert_eq!(snap.streams[0].volume_pct, Some(90));
        assert_eq!(snap.streams[1].id, "95");
        assert_eq!(snap.streams[1].friendly_name, "Discord");
        assert_eq!(snap.streams[1].volume_pct, None);
    }

    #[test]
    fn parse_pactl_wrapped_volume_and_proton_compatdata_stream_hints() {
        let stream_sample = r#"Sink Input #305
	Mute: no
	Volume: front-left: 52429 /  80% / -5.81 dB,
	        front-right: 65536 / 100% / 0.00 dB
	Properties:
		application.name = "Wine Preloader"
		media.name = "Audio Stream"
		application.process.arg0 = "/home/odin/.local/share/Steam/steamapps/compatdata/1245620/pfx/drive_c/game.exe"
		application.process.binary = "wine64-preloader"
"#;
        let streams = parse_pactl_list_sink_inputs(stream_sample);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].volume_pct, 90);
        assert_eq!(streams[0].app_id, Some(1245620));
    }

    #[test]
    fn audio_ui_prefs_serde_round_trip_and_clamping() {
        let prefs = AudioUiPrefs {
            ui_sounds_enabled: false,
            auto_mute_on_unplug: true,
            max_safe_volume_pct: 125,
        };
        let json = prefs.to_json_string().unwrap();
        let decoded = AudioUiPrefs::from_json_str(&json).unwrap();
        assert_eq!(decoded, prefs);

        let too_low = AudioUiPrefs::from_json_str(
            r#"{"ui_sounds_enabled":true,"auto_mute_on_unplug":false,"max_safe_volume_pct":15}"#,
        )
        .unwrap();
        assert_eq!(too_low.max_safe_volume_pct, MIN_SAFE_VOLUME_PCT);

        let too_high = AudioUiPrefs::from_json_str(r#"{"max_safe_volume_pct":240}"#).unwrap();
        assert_eq!(too_high.max_safe_volume_pct, MAX_SAFE_VOLUME_PCT);
        assert!(too_high.ui_sounds_enabled);
        assert!(too_high.auto_mute_on_unplug);
    }

    #[test]
    fn command_builders_validate_and_clamp() {
        let sink = set_default_sink("alsa_output.speaker").unwrap();
        assert_eq!(sink.program, "pactl");
        assert_eq!(sink.args, vec!["set-default-sink", "alsa_output.speaker"]);

        let gain = set_source_gain_clamped("@DEFAULT_AUDIO_SOURCE@", 220).unwrap();
        assert_eq!(gain.args, vec!["set-source-volume", "@DEFAULT_AUDIO_SOURCE@", "150%"]);

        let stream = set_stream_volume_clamped("88", 130, 100).unwrap();
        assert_eq!(stream.args, vec!["set-sink-input-volume", "88", "100%"]);

        let mute = set_source_mute("48", true).unwrap();
        assert_eq!(mute.args, vec!["set-source-mute", "48", "1"]);

        assert_eq!(set_default_sink(""), Err(AudioCommandError::EmptyTargetId));
        assert_eq!(set_default_sink("-bad"), Err(AudioCommandError::InvalidTargetId));
        assert_eq!(set_stream_volume_clamped("abc", 80, 100), Err(AudioCommandError::InvalidStreamId));

        let oversized = "a".repeat(MAX_AUDIO_ID_LEN + 1);
        assert_eq!(
            set_default_sink(&oversized),
            Err(AudioCommandError::InvalidTargetId)
        );
    }

    #[test]
    fn headphone_unplug_guard_handles_personal_audio_transitions() {
        let mut guard = HeadphoneUnplugGuard::default();

        let bt_hfp = AudioOutputDevice {
            id: "bluez_output.11_22.1".into(),
            friendly_name: "AirPods Pro HFP".into(),
            device_kind: AudioDeviceKind::BluetoothHandsfree,
            volume_pct: 65,
            muted: false,
            is_default: true,
            bluetooth_codec: Some(BluetoothAudioCodec::Sbc),
        };
        let speakers = AudioOutputDevice {
            id: "alsa_output.platform-sound.stereo".into(),
            friendly_name: "Built-in Speakers".into(),
            device_kind: AudioDeviceKind::BuiltInSpeakers,
            volume_pct: 80,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };

        assert_eq!(guard.observe_active_output(Some(&bt_hfp), true), None);
        assert_eq!(guard.observe_active_output(None, true), None);
        let cmd = guard
            .observe_active_output(Some(&speakers), true)
            .expect("expected auto-mute on Bluetooth HFP disconnect");
        assert_eq!(
            cmd.args,
            vec!["set-sink-mute", "alsa_output.platform-sound.stereo", "1"]
        );

        guard.reset();
        assert_eq!(guard.observe_active_output(Some(&speakers), true), None);
    }

    #[test]
    fn unplug_pref_replug_identity_mute_and_safe_volume_matrix() {
        let dev = |kind, id: &str, volume, muted| AudioOutputDevice { id: id.into(), friendly_name: id.into(),
            device_kind: kind, volume_pct: volume, muted, is_default: true, bluetooth_codec: None };
        for kind in [AudioDeviceKind::WiredHeadphones, AudioDeviceKind::BluetoothA2dp, AudioDeviceKind::BluetoothHandsfree, AudioDeviceKind::UsbAudio] {
            for enabled in [false, true] {
                for already_muted in [false, true] {
                    for limit in [0u8, 75, 255] {
                        let mut g = HeadphoneUnplugGuard::default();
                        let hp = dev(kind, "headphones", 110, already_muted);
                        let sp = dev(AudioDeviceKind::BuiltInSpeakers, "speakers", 140, false);
                        assert!(g.transition(&hp, "hp:stable", 10, true).is_none());
                        assert!(g.observe_active_output(None, enabled).is_none());
                        let action = g.transition(&sp, "sp:stable", 10, enabled);
                        assert_eq!(matches!(action, Some(HotplugAction::Mute(_))), enabled);
                        assert!(g.transition(&sp, "sp:stable", 10, enabled).is_none());
                        let back = dev(kind, "headphones", 130, true);
                        let Some(HotplugAction::Restore(p)) = g.transition(&back, "hp:stable", if enabled { 11 } else { 10 }, enabled)
                            else { panic!("matching replug lost"); };
                        let (level, unmute) = p.levels(limit, true, enabled);
                        assert_eq!(unmute, enabled && !already_muted);
                        let want = hotplug_volume(if unmute { 110 } else { 130 }, limit);
                        assert_eq!(level.unwrap_or(130), want);
                        assert!(!p.levels(limit, false, enabled).1, "independent port must not unmute");
                        assert!(!p.levels(limit, true, false).1, "switch disabled before restore");
                        assert!(g.transition(&back, "hp:stable", 11, enabled).is_none(), "one shot only");
                    }
                }
            }
        }
        let hp = dev(AudioDeviceKind::WiredHeadphones, "same.name", 60, false);
        let sp = dev(AudioDeviceKind::BuiltInSpeakers, "same.name", 80, false);
        for (key, epoch) in [("other:serial", 1), ("original:serial", 3)] {
            let mut g = HeadphoneUnplugGuard::default();
            g.transition(&hp, "original:serial", 0, true);
            g.transition(&sp, "speaker:serial", 0, true);
            assert!(g.transition(&hp, key, epoch, true).is_none(), "wrong endpoint or intervening writes");
        }
    }

    #[test]
    fn removable_route_returns_only_on_unique_stable_identity_and_never_replays_boost() {
        let dev = |kind, id: &str| AudioOutputDevice {
            id: id.into(),
            friendly_name: "unchanged label".into(),
            device_kind: kind,
            volume_pct: 145,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };
        let usb_key = |base: &str, witness: &str| format!("{base}{USB_WITNESS_MARKER}{witness}");
        let sp = dev(AudioDeviceKind::BuiltInSpeakers, "alsa_output.platform");
        for (kind, id, before_key, after_key, may_renumber) in [
            (
                AudioDeviceKind::WiredHeadphones,
                "alsa_output.platform",
                "before".to_owned(),
                "after".to_owned(),
                false,
            ),
            (
                AudioDeviceKind::BluetoothA2dp,
                "bluez_output.AA_BB.1",
                "before".to_owned(),
                "after".to_owned(),
                true,
            ),
            (
                AudioDeviceKind::UsbAudio,
                "alsa_output.usb-safe-DAC.analog-stereo",
                usb_key("before", "vid=1234:pid=5678:sn=DAC-A-001"),
                usb_key("after", "vid=1234:pid=5678:sn=DAC-A-001"),
                true,
            ),
            (
                AudioDeviceKind::UsbAudio,
                "alsa_output.usb-safe-DAC.analog-stereo",
                "before".to_owned(),
                "after".to_owned(),
                false,
            ),
            (
                AudioDeviceKind::UsbAudio,
                "alsa_output.usb-safe-DAC.analog-stereo",
                usb_key("before", "vid=1234:pid=5678:sn=DAC-A-001"),
                usb_key("after", "vid=1234:pid=5678:sn=DAC-B-002"),
                false,
            ),
            (
                AudioDeviceKind::WiredHeadphones,
                "alsa_output.usb-headset.analog-stereo",
                usb_key("before", "vid=1234:pid=9999:sn=HS-A-001"),
                usb_key("after", "vid=1234:pid=9999:sn=HS-A-001"),
                true,
            ),
            (
                AudioDeviceKind::WiredHeadphones,
                "alsa_output.usb-headset.analog-stereo",
                "before".to_owned(),
                "after".to_owned(),
                false,
            ),
            (
                AudioDeviceKind::BluetoothA2dp,
                "53",
                "before".to_owned(),
                "after".to_owned(),
                false,
            ),
        ] {
            let a = dev(kind, id);
            let mut g = HeadphoneUnplugGuard::default();
            g.transition(&a, &before_key, 2, true);
            assert!(matches!(
                g.transition(&sp, "built-in", 2, true),
                Some(HotplugAction::Mute(_))
            ));
            let plan = g.transition(&a, &after_key, 3, true);
            assert_eq!(plan.is_some(), may_renumber);
            if let Some(HotplugAction::Restore(plan)) = plan {
                assert_eq!(
                    plan.levels(150, false, true),
                    (Some(DEFAULT_SAFE_VOLUME_PCT), false)
                );
                assert_eq!(plan.levels(65, false, true), (Some(65), false));
            }
            let other = dev(kind, "different-name");
            assert!(!same_returned_output(&a, &other, &before_key, &after_key));
        }
    }

    #[test]
    fn mixer_report_does_not_round_a_measured_nonzero_channel_to_silence() {
        assert_eq!(parse_wpctl_vol_block("0.003 MUTED"), (Some(1), true));
        assert_eq!(parse_wpctl_vol_block("0.00"), (Some(0), false));
        assert_eq!(parse_wpctl_vol_block("MUTED"), (None, true));
        assert_eq!(parse_pactl_volume_pct("0%, 1%, 0%, 0%"), Some(1));
        assert_eq!(parse_pactl_volume_pct("0%, 0%"), Some(0));
        assert_eq!(parse_pactl_volume_pct("unknown"), None);
    }

    #[test]
    fn route_return_needs_observed_absence_reappearance_and_permission() {
        let mut e = ReturnEdge::default();
        assert!(!e.observe(Some(true), true));
        assert!(!e.observe(None, true));
        assert!(!e.observe(Some(false), true));
        assert!(!e.observe(None, true));
        assert!(!e.observe(Some(true), false));
        assert!(e.observe(Some(true), true));
        e.submitted = true;
        assert!(!e.observe(Some(true), true));
        assert!(!e.observe(Some(false), true));
        assert!(e.observe(Some(true), true));
    }

    #[test]
    fn wake_route_rejects_torn_default_inventory_and_recycled_node() {
        let node = |id: &str| WpctlNodeEntry { id: id.into(), friendly_name: "USB DAC".into(),
            volume_pct: Some(76), muted: false, is_default: true };
        let mut snap = WpctlStatusSnapshot { sinks: vec![node("62"), node("74")], ..Default::default() };
        assert!(!snap.matches_route(false, "62", "USB DAC", true));
        snap.sinks.pop();
        snap.sources.push(node("62"));
        assert!(!snap.matches_route(false, "62", "USB DAC", false));
        snap.sources.clear();
        assert!(snap.matches_route(false, "62", "USB DAC", true));
        assert!(!snap.matches_route(false, "74", "USB DAC", true));
    }

    #[test]
    fn busy_worker_reoffers_only_fresh_unchanged_personal_output_once() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let until = now + HeadphoneUnplugGuard::RESTORE_GRACE;
        let device = AudioOutputDevice { id: "bluez_output.headset".into(), friendly_name: "BT".into(),
            device_kind: AudioDeviceKind::BluetoothA2dp, volume_pct: 62, muted: true,
            is_default: true, bluetooth_codec: None };
        let mut previously = device.clone();
        previously.muted = false;
        let plan = ReplugPlan { personal_key: "serial:12".into(), speaker_key: "speaker".into(),
            previous: previously, observed: device.clone(), write_epoch: 4, protected: true };
        let guard = || HeadphoneUnplugGuard { pending_restore: Some((now, plan.clone())), ..Default::default() };
        let mut active = guard();
        assert!(active.take_pending_restore(&device, "serial:12", 4, now).is_some());
        assert!(active.take_pending_restore(&device, "serial:12", 4, now).is_none());
        assert!(guard().take_pending_restore(&device, "serial:11", 4, now).is_none());
        assert!(guard().take_pending_restore(&device, "serial:12", 5, now).is_none());
        assert!(guard().take_pending_restore(&device, "serial:12", 4, until).is_none());
        assert!(guard().take_pending_restore(&device, "serial:12", 4, now - Duration::from_millis(1)).is_none());
        let mut retry = guard();
        let before_end = until - Duration::from_millis(1);
        retry.pending_restore = retry.take_pending_restore(&device, "serial:12", 4, before_end);
        assert!(retry.pending_restore.is_some());
        assert!(retry.take_pending_restore(&device, "serial:12", 4, until).is_none(), "retry must not extend grace");
        let mut unknown = guard();
        let old_lease = std::sync::Arc::downgrade(&unknown.lifetime);
        assert!(unknown.observe_active_output(None, true).is_none());
        assert!(old_lease.upgrade().is_none());
        assert!(unknown.take_pending_restore(&device, "serial:12", 4, before_end).is_none());
        let mut user_changed = device.clone();
        user_changed.volume_pct = 0;
        assert!(guard().take_pending_restore(&user_changed, "serial:12", 4, now).is_none());
        user_changed = device.clone();
        user_changed.muted = false;
        assert!(guard().take_pending_restore(&user_changed, "serial:12", 4, now).is_none());
    }

    #[test]
    fn device_kind_localized_labels_cover_all_variants() {
        let kinds = [
            AudioDeviceKind::BuiltInSpeakers,
            AudioDeviceKind::WiredHeadphones,
            AudioDeviceKind::HdmiDisplayPort,
            AudioDeviceKind::BluetoothA2dp,
            AudioDeviceKind::BluetoothHandsfree,
            AudioDeviceKind::UsbAudio,
        ];
        for active in i18n::Lang::ALL {
            crate::builtin::with_language(active, || {
                let zh = active == i18n::Lang::SimplifiedChinese;
                for kind in kinds {
                    assert_eq!(kind.label_for_lang(active), i18n::tr(kind.label_en()));
                    assert_eq!(kind.display_name(false), i18n::tr(kind.label_en()));
                    assert_eq!(kind.display_name(true), kind.display_name(false));
                    assert_eq!(kind.label_zh_cn(), fixed_label(i18n::Lang::SimplifiedChinese, kind.label_en()));
                }
                for (profile, key) in [
                    ("a2dp-sink", "High Fidelity (A2DP)"),
                    ("headset-head-unit", "Handsfree (HFP/HSP)"),
                    ("hfp", "Handsfree (HFP/HSP)"),
                    ("hsp", "Handsfree (HFP/HSP)"),
                    ("off", "Off|Bluetooth profile"),
                    ("unrecognized", "Default|Bluetooth profile"),
                ] {
                    let card = BluetoothAudioCardInfo {
                        card_name: String::new(), device_name: String::new(),
                        active_profile: profile.to_owned(), active_codec: BluetoothAudioCodec::Unknown,
                        profiles: Vec::new(),
                    };
                    assert_eq!(card.active_mode_label(zh), i18n::tr(key));
                    if profile == "a2dp-sink" {
                        let expected = match active {
                            i18n::Lang::English => "High Fidelity (A2DP)",
                            i18n::Lang::SimplifiedChinese => "高音质 (A2DP)",
                            i18n::Lang::Spanish => "Alta fidelidad (A2DP)",
                            i18n::Lang::French => "Haute fidélité (A2DP)",
                            i18n::Lang::Russian => "Высокое качество (A2DP)",
                        };
                        assert_eq!(card.active_mode_label(zh), expected);
                    }
                    assert_eq!(card.active_mode_label(!zh), i18n::tr(key));
                }
                assert_eq!(active, i18n::language());
            });
        }
    }

    #[test]
    fn audio_prefs_cache_reloads_and_unplug_guard_honors_auto_mute_false() {
        let dir = std::env::temp_dir().join(format!(
            "aurora_audio_prefs_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join(AUDIO_PREFS_FILENAME);

        let initial = AudioUiPrefs {
            ui_sounds_enabled: true,
            auto_mute_on_unplug: false,
            max_safe_volume_pct: 75,
        };
        std::fs::write(&path, initial.to_json_string().unwrap()).expect("write prefs");

        let mut cache = AudioPrefsCache::new(path.clone());
        let loaded = cache.refresh();
        assert!(!loaded.auto_mute_on_unplug);
        assert_eq!(loaded.max_safe_volume_pct, 75);
        assert_eq!(clamp_volume_to_ceiling(95, loaded.max_safe_volume_pct), 75);

        let mut guard = HeadphoneUnplugGuard::default();
        let wired = AudioOutputDevice {
            id: "alsa_output.headphones".into(),
            friendly_name: "Wired Headphones".into(),
            device_kind: AudioDeviceKind::WiredHeadphones,
            volume_pct: 60,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };
        let speakers = AudioOutputDevice {
            id: "alsa_output.speakers".into(),
            friendly_name: "Built-in Speakers".into(),
            device_kind: AudioDeviceKind::BuiltInSpeakers,
            volume_pct: 60,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };
        assert_eq!(guard.observe_active_output(Some(&wired), loaded.auto_mute_on_unplug), None);
        assert_eq!(guard.observe_active_output(Some(&speakers), loaded.auto_mute_on_unplug), None);

        // New per-stream mute & default source builders validate inputs.
        assert_eq!(
            set_stream_mute("42", true).unwrap().args,
            vec!["set-sink-input-mute", "42", "1"]
        );
        assert!(set_stream_mute("bad", true).is_err());
        assert_eq!(
            set_default_source("55").unwrap().args,
            vec!["set-default-source", "55"]
        );
        assert!(set_default_source("").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_pactl_bluetooth_cards_codec_and_profiles() {
        let sample = r#"Card #40
	Name: alsa_card.platform-sound
	Driver: alsa
	Active Profile: HiFi

Card #52
	Name: bluez_card.AA_BB_CC_DD_EE_FF
	Driver: module-bluez5-device.c
	Properties:
		device.description = "WH-1000XM5"
		api.bluez5.alias = "Sony WH-1000XM5"
		api.bluez5.codec = "ldac"
	Profiles:
		a2dp-sink-ldac: High Fidelity Playback (A2DP Sink, codec LDAC) (sinks: 1, sources: 0, priority: 20, available: yes)
		a2dp-sink-aac: High Fidelity Playback (A2DP Sink, codec AAC) (sinks: 1, sources: 0, priority: 18, available: no)
		headset-head-unit-msbc: Headset Head Unit (HSP/HFP, codec mSBC) (sinks: 1, sources: 1, priority: 10, available: yes)
		off: Off (sinks: 0, sources: 0, priority: 0, available: yes)
	Active Profile: a2dp-sink-ldac
"#;
        let cards = parse_pactl_list_cards_bluetooth(sample);
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(card.card_name, "bluez_card.AA_BB_CC_DD_EE_FF");
        assert_eq!(card.device_name, "Sony WH-1000XM5");
        assert_eq!(card.active_codec, BluetoothAudioCodec::Ldac);
        assert_eq!(card.active_profile, "a2dp-sink-ldac");
        assert_eq!(card.profiles.len(), 2);
        assert!(card.profiles[0].is_a2dp);
        assert!(card.profiles[1].is_headset);

        let cmd = set_card_profile(&card.card_name, "headset-head-unit-msbc").unwrap();
        assert_eq!(cmd.program, "pactl");
        assert_eq!(
            cmd.args,
            vec![
                "set-card-profile",
                "bluez_card.AA_BB_CC_DD_EE_FF",
                "headset-head-unit-msbc",
            ]
        );
        assert!(set_card_profile("-bad", "a2dp-sink").is_err());
        assert!(set_card_profile("bluez_card.1", "a2dp;rm").is_err());
    }
}
/// Settings-only observations. Keep the QAM and scoped recording contracts
/// separate: this path never starts a capture stream or consults recording grants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture) struct SettingsAudioServer {
    pub(in crate::bigpicture) cookie: u32,
    pub(in crate::bigpicture) socket_device: u64,
    pub(in crate::bigpicture) socket_inode: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture) enum SettingsAudioKind {
    Output,
    Input,
    Stream,
    Card,
}

impl SettingsAudioKind {
    pub(in crate::bigpicture) const fn inventory(self) -> &'static str {
        match self {
            Self::Output => "sinks",
            Self::Input => "sources",
            Self::Stream => "sink-inputs",
            Self::Card => "cards",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture) struct SettingsAudioTarget {
    pub(in crate::bigpicture) server: SettingsAudioServer,
    pub(in crate::bigpicture) kind: SettingsAudioKind,
    pub(in crate::bigpicture) index: u32,
    pub(in crate::bigpicture) serial: u64,
    // Endpoint/card: native name. Stream: internal route key, never an argv target.
    pub(in crate::bigpicture) name: String,
}

impl SettingsAudioTarget {
    pub(in crate::bigpicture) fn menu_key(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut opaque = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut opaque);
        format!("{:016x}", opaque.finish())
    }
}

#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct SettingsAudioNode {
    pub(in crate::bigpicture) target: SettingsAudioTarget,
    pub(in crate::bigpicture) label: String,
    pub(in crate::bigpicture) volume: Option<u8>,
    pub(in crate::bigpicture) mute: Option<bool>,
    pub(in crate::bigpicture) is_default: bool,
    pub(in crate::bigpicture) active_profile: Option<String>,
    pub(in crate::bigpicture) profiles: Vec<String>,
}

#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct SettingsAudioSnapshot {
    pub(in crate::bigpicture) server: SettingsAudioServer,
    pub(in crate::bigpicture) nodes: Vec<SettingsAudioNode>,
    // None is unobserved, not "there are no captures".
    pub(in crate::bigpicture) captures_idle: Option<bool>,
    pub(in crate::bigpicture) policy: Option<SettingsRoutePolicy>,
}

impl SettingsAudioNode {
    // Pulse's index and Wire's node id are different namespaces. This pure
    // comparison associates a current graph presentation with an independently
    // inspected source; it never confers write permission.
    pub(super) fn matches_wire_source(&self, serial: u64, name: &str) -> bool {
        self.is_default && self.target.kind == SettingsAudioKind::Input
            && serial != 0 && self.target.serial == serial
            && !name.is_empty() && !name.ends_with(".monitor") && self.target.name == name
    }
}

impl SettingsAudioSnapshot {
    pub(in crate::bigpicture) fn current(&self, kind: SettingsAudioKind) -> Option<&SettingsAudioNode> {
        let mut rows = self.nodes.iter().filter(|row| row.target.kind == kind && row.is_default);
        let first = rows.next()?;
        rows.next().is_none().then_some(first)
    }

    fn matching(&self, target: &SettingsAudioTarget) -> Option<&SettingsAudioNode> {
        if self.server != target.server || target.serial == 0 || target.index == u32::MAX {
            return None;
        }
        let mut rows = self.nodes.iter().filter(|row| row.target.kind == target.kind
            && (row.target.index == target.index || row.target.serial == target.serial));
        let first = rows.next()?;
        (&first.target == target && rows.next().is_none()).then_some(first)
    }

    #[cfg(any(target_os = "linux", test))]
    fn matches_level_target(&self, target: &SettingsAudioTarget) -> bool {
        match target.kind {
            SettingsAudioKind::Stream => target.name.starts_with(SETTINGS_STREAM_ROUTE_PREFIX),
            SettingsAudioKind::Output | SettingsAudioKind::Input => {
                self.current(target.kind).is_some_and(|current| &current.target == target)
            }
            SettingsAudioKind::Card => false,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::bigpicture) fn settings_audio_server_info(raw: &str) -> Option<(u32, Option<&str>, Option<&str>)> {
    let unique = |label: &str| {
        let mut values = raw.lines().filter_map(|line| line.strip_prefix(label)).map(str::trim);
        let result = values.next().filter(|s| !s.is_empty())?;
        values.next().is_none().then_some(result)
    };
    if !unique("Server Name:")?.contains("PipeWire") {
        return None;
    }
    let cookie = unique("Cookie:")?.replace(':', "");
    let cookie = u32::from_str_radix(&cookie, 16).ok().filter(|value| *value != 0)?;
    Some((cookie, unique("Default Sink:"), unique("Default Source:")))
}

#[cfg(any(target_os = "linux", test))]
fn settings_audio_serial(value: &serde_json::Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok()).filter(|v| *v > 0)
}

#[cfg(any(target_os = "linux", test))]
const SETTINGS_STREAM_ROUTE_PREFIX: &str = "pulse-stream/";

#[cfg(any(target_os = "linux", test))]
fn settings_stream_route_key(row: &serde_json::Value, props: &serde_json::Value) -> Option<String> {
    // These belong to the same native sink-input row. Client index and the
    // security PID are identity, not a label, and do not attest kernel birth.
    let bound_index = |key: &str| u32::try_from(row[key].as_u64()?).ok().filter(|n| *n != u32::MAX);
    let sink = bound_index("sink")?;
    let client = bound_index("client")?;
    let secure_pid = match props.get("pipewire.sec.pid") {
        None => 0,
        Some(pid) => u32::try_from(settings_audio_serial(pid)?).ok().filter(|pid| *pid > 1)?,
    };
    // A launcher/compatibility host can keep its client, PID, sink-input and
    // display name while handing playback to another title. A structured
    // game claim can only narrow this route, never authorize it by itself.
    let mut game = None;
    for key in ["steam.app_id", "SteamAppId", "application.steam_app_id"] {
        if let Some(value) = props.get(key) {
            let id = u32::try_from(settings_audio_serial(value)?).ok()?;
            if game.replace(id).is_some_and(|prior| prior != id) {
                return None;
            }
        }
    }
    let route = format!("{SETTINGS_STREAM_ROUTE_PREFIX}{sink}/{client}/{secure_pid}");
    Some(match game {
        Some(id) => format!("{route}/steam/{id}"),
        None => route,
    })
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::bigpicture) fn settings_audio_nodes(
    raw: &str,
    kind: SettingsAudioKind,
    server: SettingsAudioServer,
    default: Option<&str>,
) -> Option<Vec<SettingsAudioNode>> {
    let raw_limit = 4 * 1024 * 1024;
    if raw.len() > raw_limit {
        return None;
    }
    let values = serde_json::from_str::<Vec<serde_json::Value>>(raw).ok()?;
    let mut result = Vec::new();
    use std::collections::BTreeSet;
    let (mut seen_indices, mut seen_serials) = (BTreeSet::new(), BTreeSet::new());
    let (mut ambiguous_indices, mut ambiguous_serials) = (BTreeSet::new(), BTreeSet::new());
    let (mut internal_indices, mut internal_serials) = (BTreeSet::new(), BTreeSet::new());
    for row in values {
        let props = row.get("properties").unwrap_or(&serde_json::Value::Null);
        let name = row["name"].as_str().unwrap_or("");
        let prop = |key: &str| props.get(key).and_then(serde_json::Value::as_str);
        if kind == SettingsAudioKind::Input && (name.ends_with(".monitor")
            || prop("device.class") == Some("monitor")
            || prop("media.class") == Some("Audio/Sink")) {
            continue;
        }
        let Some(index) = row["index"].as_u64().and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n != u32::MAX) else { continue; };
        // Retain unknown rows for presentation. Serial zero will never authorize
        // a write, including when the server exposes an app's name but no volume.
        let serial = props.get("object.serial").and_then(settings_audio_serial).unwrap_or(0);
        if kind == SettingsAudioKind::Output && mono::auxiliary_inlet(Some(name)) {
            internal_indices.insert(index);
            if serial != 0 { internal_serials.insert(serial); }
            // Do not expose the virtual row's fictitious current volume/mute.
            // Physical rows remain available, but none inherits its default.
            continue;
        }
        let target_name = if kind == SettingsAudioKind::Stream {
            // Count even omitted or incomplete rows before admitting any
            // readback. A loopback or restarted app can claim the same ID.
            if !seen_indices.insert(index) { ambiguous_indices.insert(index); }
            if serial != 0 && !seen_serials.insert(serial) { ambiguous_serials.insert(serial); }
            if mono::auxiliary_outlet(prop("node.name"), prop("node.group")) {
                continue;
            }
            settings_stream_route_key(&row, props).unwrap_or_default()
        } else {
            name.to_owned()
        };
        let binary_label = if kind == SettingsAudioKind::Stream { prop("application.process.binary") } else { None };
        let label = [row["description"].as_str(), prop("application.name"), prop("media.name"),
            prop("device.description"), row["name"].as_str(), binary_label]
            .into_iter().flatten().find_map(|text| {
                let clean = text.trim().chars().filter(|c| !c.is_control()).take(120).collect::<String>();
                let clean = clean.trim();
                (!clean.is_empty()).then(|| clean.to_owned())
            }).unwrap_or_default();
        let volume = row["volume"].as_object().filter(|channels| !channels.is_empty())
            .and_then(|channels| {
                let values = channels.values().map(|entry| {
                    entry["value_percent"].as_str()?.strip_suffix('%')?.trim().parse::<u16>().ok()
                }).collect::<Option<Vec<_>>>()?;
                values.into_iter().max().and_then(|value| u8::try_from(value).ok())
            });
        let mut profiles = Vec::new();
        let profile_available = |v: &serde_json::Value| {
            matches!(v["available"].as_str(), Some("yes" | "unknown"))
                || v["available"].as_bool() == Some(true)
        };
        if let Some(entries) = row["profiles"].as_object() {
            profiles.extend(entries.iter().filter(|(_, v)| profile_available(v))
                .map(|(key, _)| key.clone()));
        } else if let Some(entries) = row["profiles"].as_array() {
            profiles.extend(entries.iter().filter(|v| profile_available(v))
                .filter_map(|v| v["name"].as_str().map(str::to_owned)));
        }
        let active_profile = row["active_profile"].as_str()
            .or_else(|| row["active_profile"]["name"].as_str()).map(str::to_owned);
        result.push(SettingsAudioNode {
            target: SettingsAudioTarget { server, kind, index, serial, name: target_name },
            label, volume, mute: row["mute"].as_bool(),
            is_default: !name.is_empty() && default == Some(name), active_profile, profiles,
        });
    }
    if kind == SettingsAudioKind::Stream {
        // Keep labels but never publish an unverifiable mute/gain or reuse an
        // old control key. Other tracks retain their independently read levels.
        for node in &mut result {
            let target = &mut node.target;
            if target.serial == 0 || target.name.is_empty()
                || ambiguous_indices.contains(&target.index) || ambiguous_serials.contains(&target.serial)
            {
                target.name.clear();
                node.volume = None;
                node.mute = None;
            }
        }
    }
    if kind == SettingsAudioKind::Output {
        // Excluding an internal node must not make a reused/ambiguous identity
        // look like a positively confirmed physical output.
        for node in &mut result {
            if internal_indices.contains(&node.target.index) || internal_serials.contains(&node.target.serial) {
                node.target.serial = 0;
                node.volume = None;
                node.mute = None;
                node.is_default = false;
            }
        }
    }
    Some(result)
}

// A physical default reported by Pulse is not a configured preference. Bind the
// policy to the native socket, core, manager and metadata object generations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct SettingsRoutePolicy {
    pub(in crate::bigpicture) socket: (u64, u64),
    authority: (u64, u64, u64),
    pub(in crate::bigpicture) configured: [Option<String>; 2],
    endpoints: Vec<(SettingsAudioKind, String, u64)>,
    // Capability is attached only by the same-runtime, read-only CLI probe.
    clear_binary: Option<WpctlBinaryStamp>,
    clear_direction: [bool; 2],
}

// Fixed executable identity, not a version guess or an endpoint supplied by UI.
pub(in crate::bigpicture) type WpctlBinaryStamp = (u64,u64,u64,i64,i64,i64,i64);

#[cfg(any(target_os = "linux", test))]
fn directional_clear_help(help: &str) -> bool {
    // Global --help is read-only. Require an explicit single-ID command
    // declaration; merely mentioning the command is not proof of its syntax.
    if help.len() > 64 * 1024 { return false; }
    help.lines().any(|line| {
        let line = line.trim();
        let line = line.strip_prefix("Command:").unwrap_or(line).trim();
        let mut tokens = line.split_whitespace();
        tokens.next() == Some("clear-default")
            && matches!(tokens.next(), Some("[ID]" | "<ID>" | "ID"))
    })
}

impl SettingsRoutePolicy {
    pub(in crate::bigpicture) fn index(kind: SettingsAudioKind) -> Option<usize> {
        match kind { SettingsAudioKind::Output => Some(0), SettingsAudioKind::Input => Some(1), _ => None }
    }

    pub(in crate::bigpicture) fn includes(&self, target: &SettingsAudioTarget) -> bool {
        target.serial > 0 && !target.name.is_empty() &&
            self.endpoints.iter().filter(|(k, n, _)| *k == target.kind && n == &target.name)
                .map(|(_, _, s)| *s).eq(std::iter::once(target.serial))
    }

    pub(in crate::bigpicture) fn can_clear(&self, kind: SettingsAudioKind) -> bool {
        Self::index(kind).is_some_and(|i|
            self.clear_binary.is_some() && self.clear_direction[i] && self.configured[i].is_some())
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::bigpicture) fn observe_clear_capability(
        &mut self, help: &str, status: &str, stamp: WpctlBinaryStamp,
    ) {
        self.clear_binary = None;
        self.clear_direction = [false; 2];
        if !directional_clear_help(help) || configured_status(status).as_ref() != Some(&self.configured) {
            return;
        }
        // The same CLI must expose the actual configured device in the
        // documented direction slot. A different or absent ID is not evidence.
        self.clear_binary = Some(stamp);
        let mut section = false;
        for raw in status.lines() {
            let line = raw.trim_start_matches(|c: char| c.is_whitespace() || "│├└─|".contains(c)).trim_end();
            if line == "Default Configured Devices:" { section = true; continue; }
            if !section { continue; }
            let Some((slot, rest)) = line.split_once('.') else { continue; };
            let mut fields = rest.split_whitespace();
            let i = match (slot.trim(), fields.next()) {
                ("0", Some("Audio/Sink")) => 0,
                ("1", Some("Audio/Source")) => 1,
                _ => continue,
            };
            self.clear_direction[i] = fields.next() == self.configured[i].as_deref()
                && fields.next().is_none();
        }
    }

    pub(in crate::bigpicture) fn clear_binary(&self) -> Option<WpctlBinaryStamp> {
        self.clear_binary
    }

    #[cfg(any(target_os = "linux", test))]
    fn clear_receipt(&self, after: &Self, kind: SettingsAudioKind) -> bool {
        let Some(i) = Self::index(kind) else { return false; };
        self.can_clear(kind) && self.socket == after.socket && self.authority == after.authority
            && self.clear_binary == after.clear_binary && self.endpoints == after.endpoints
            && after.configured[i].is_none()
            && self.configured[1-i] == after.configured[1-i]
    }

    fn pin_receipt(&self, after: &Self, target: &SettingsAudioTarget) -> bool {
        let Some(i) = Self::index(target.kind) else { return false; };
        self.socket == after.socket && self.authority == after.authority
            && self.includes(target) && after.includes(target)
            && after.configured[i].as_deref() == Some(target.name.as_str())
            && self.configured[1-i] == after.configured[1-i]
    }
}

// wpctl status -n is already used by the native host. Only its explicitly
// identified, completely decoded configuration section can witness an empty
// preference. An absent/renamed/truncated section is NOT the automatic state.
#[cfg(any(target_os = "linux", test))]
fn configured_status(raw: &str) -> Option<[Option<String>; 2]> {
    if raw.len() > 1024 * 1024 { return None; }
    let mut values = [None, None];
    let mut settings = false;
    let mut section = false;
    for raw_line in raw.lines() {
        let line = raw_line.trim_start_matches(|c: char| c.is_whitespace() || "│├└─|".contains(c)).trim_end();
        if line == "Settings" {
            if settings { return None; }
            settings = true;
        } else if settings && line == "Default Configured Devices:" {
            if section { return None; }
            section = true;
        } else if section && !line.is_empty() {
            let (slot, rest) = line.split_once('.')?;
            slot.trim().parse::<u32>().ok()?;
            let mut fields = rest.split_whitespace();
            let class = fields.next()?;
            let name = fields.next()?;
            if fields.next().is_some() || name.starts_with(['-', '@']) || name.chars().any(char::is_control) { return None; }
            let i = match class { "Audio/Sink" => 0, "Audio/Source" => 1, "Video/Source" => continue, _ => return None };
            if values[i].replace(name.to_string()).is_some() { return None; }
        }
    }
    section.then_some(values)
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::bigpicture) fn settings_route_policy(
    dump: &[u8], status: &str, socket: (u64,u64), pulse: &SettingsAudioSnapshot,
) -> Option<SettingsRoutePolicy> {
    use SettingsAudioKind::{Input, Output};
    use serde_json::Value;
    if dump.len() > 4 * 1024 * 1024 { return None; }
    let rows: Vec<Value> = serde_json::from_slice(dump).ok()?;
    fn unique(mut xs: Vec<&serde_json::Value>) -> Option<&serde_json::Value> { (xs.len() == 1).then(|| xs.pop().unwrap()) }
    let core = unique(rows.iter().filter(|v| v["type"] == "PipeWire:Interface:Core" && v["id"] == 0).collect())?;
    let cookie = settings_audio_serial(&core["info"]["cookie"])?;
    let metadata = unique(rows.iter().filter(|v| v["type"] == "PipeWire:Interface:Metadata"
        && (v["props"]["metadata.name"] == "default" || v["info"]["props"]["metadata.name"] == "default")).collect())?;
    let mp = metadata.get("props").or_else(||metadata["info"].get("props"))?;
    let meta_serial = settings_audio_serial(&mp["object.serial"])?;
    let owner = settings_audio_serial(&mp["client.id"])?;
    let manager = unique(rows.iter().filter(|v| v["type"] == "PipeWire:Interface:Client"
        && v["id"].as_u64() == Some(owner) && v["info"]["props"]["application.process.binary"] == "wireplumber").collect())?;
    let manager_serial = settings_audio_serial(&manager["info"]["props"]["object.serial"])?;
    let mut endpoints = vec![];
    for v in rows.iter().filter(|v| v["type"] == "PipeWire:Interface:Node") {
        let p = &v["info"]["props"];
        let kind = match p["media.class"].as_str() { Some("Audio/Sink") => Output, Some("Audio/Source") => Input, _ => continue };
        let (Some(name), Some(serial)) = (p["node.name"].as_str(), settings_audio_serial(&p["object.serial"])) else { continue; };
        if name.is_empty() || name.chars().any(char::is_control) || name.ends_with(".monitor") { continue; }
        endpoints.push((kind, name.to_owned(), serial));
    }
    endpoints.sort_by(|a,b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)));
    let mut resolved = [None, None];
    let mut configured = [None, None];
    for item in metadata.get("metadata")?.as_array()? {
        if item["subject"] != 0 { continue; }
        let dst = match item["key"].as_str()? {
            "default.audio.sink" => &mut resolved[0], "default.audio.source" => &mut resolved[1],
            "default.configured.audio.sink" => &mut configured[0], "default.configured.audio.source" => &mut configured[1],
            _ => continue,
        };
        let val = &item["value"];
        let decoded: Value;
        let name = if let Some(json) = val.as_str() {
            decoded = serde_json::from_str(json).ok()?; decoded["name"].as_str()?
        } else { val["name"].as_str()? };
        if name.trim().is_empty() || dst.replace(name.to_owned()).is_some() { return None; }
    }
    if configured != configured_status(status)? { return None; }
    let result = SettingsRoutePolicy { socket, authority:(cookie, manager_serial, meta_serial),
        configured, endpoints, clear_binary: None, clear_direction: [false;2] };
    for (i, kind) in [Output, Input].into_iter().enumerate() {
        match (resolved[i].as_deref(), pulse.current(kind)) {
            (Some(name), Some(node)) if name == node.target.name && result.includes(&node.target) => (),
            (None, None) => (),
            _ => return None,
        }
    }
    Some(result)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum SettingsAudioEdit {
    Gain { was: u8, to: u8, muted: bool },
    // An already-muted input cannot be unmuted by this Settings surface.
    Mute { was: bool, to: bool },
    Route { previous: Option<SettingsAudioTarget> },
    Pin { previous: Option<SettingsAudioTarget>, policy: SettingsRoutePolicy, ceiling: u8, input_mute: Option<bool> },
    FollowDefault { policy: SettingsRoutePolicy, ceiling: u8, input_mute: Option<bool> },
    Profile { was: String, to: String },
}

#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct SettingsAudioRequest {
    pub(in crate::bigpicture) target: SettingsAudioTarget,
    pub(in crate::bigpicture) edit: SettingsAudioEdit,
}

// Each write owns one continuous observation interval. A matching sample
// cannot revive a receipt after contrary route, target or mute evidence.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(in crate::bigpicture) struct SettingsDeviceReceiptFence {
    revoked: bool,
    selected: bool,
}

#[cfg(any(target_os = "linux", test))]
impl SettingsDeviceReceiptFence {
    pub(in crate::bigpicture) fn observe(
        &mut self, request: &SettingsAudioRequest,
        before: &SettingsAudioSnapshot, after: &SettingsAudioSnapshot, routes_continuous: bool,
    ) -> bool {
        if !routes_continuous { self.revoked = true; }
        if self.revoked { return false; }
        use SettingsAudioEdit::*;
        let compatible = match (request.target.kind, &request.edit) {
            (SettingsAudioKind::Input, Gain { .. } | Mute { .. }) =>
                after.matching(&request.target).is_some() && after.matches_level_target(&request.target),
            (SettingsAudioKind::Output | SettingsAudioKind::Stream, Gain { muted, .. }) => after.matching(&request.target).is_some_and(|row|
                after.matches_level_target(&request.target) && row.volume.is_some()
                    && row.mute == Some(*muted)),
            // A recycled sink-input index is not a continuation of the old
            // gesture, even if a later sample happens to match its levels.
            (SettingsAudioKind::Stream, Mute { .. }) => after.matching(&request.target).is_some_and(|row|
                after.matches_level_target(&request.target) && row.mute.is_some()),
            (SettingsAudioKind::Output, Route { previous } | Pin { previous, .. }) => {
                let same_mute = before.matching(&request.target).and_then(|row| row.mute)
                    .is_some_and(|mute| after.matching(&request.target)
                        .is_some_and(|row| row.mute == Some(mute)));
                let current = after.current(SettingsAudioKind::Output);
                let requested = current.is_some_and(|node| node.target == request.target);
                let still_previous = match previous {
                    Some(target) => current.is_some_and(|node| &node.target == target)
                        && after.matching(target).is_some(),
                    // Only a genuinely absent prior default may stay absent;
                    // ambiguous defaults must never be treated as absence.
                    None => !after.nodes.iter().any(|row|
                        row.target.kind == SettingsAudioKind::Output && row.is_default),
                };
                let compatible = same_mute && (requested || !self.selected && still_previous);
                if compatible && requested { self.selected = true; }
                compatible
            }
            // Auto intentionally permits a policy-selected candidate.
            // Other edits retain their existing confirmation contracts.
            _ => true,
        };
        self.revoked = !compatible;
        compatible
    }
}

impl SettingsAudioRequest {
    // Reset lets WirePlumber choose a candidate (rather than setting a
    // predicted endpoint). Admit only a complete inventory of safe candidates.
    // Preserve mute if the currently selected input is muted, and never start
    // or switch a capture while its idle state is unknown.
    #[cfg(any(target_os = "linux", test))]
    fn safe_clear_candidates(
        snapshot: &SettingsAudioSnapshot, policy: &SettingsRoutePolicy, kind: SettingsAudioKind,
        ceiling: u8, input_mute: Option<bool>,
    ) -> bool {
        use SettingsAudioKind::*;
        if kind == Input && (snapshot.captures_idle != Some(true) || input_mute.is_none()) {
            return false;
        }
        let mut candidates = snapshot.nodes.iter().filter(|node| node.target.kind == kind).peekable();
        if candidates.peek().is_none() { return false; }
        let count = policy.endpoints.iter().filter(|(k,_,_)| *k == kind).count();
        candidates.clone().count() == count && candidates.all(|node|
            policy.includes(&node.target) && snapshot.matching(&node.target).is_some()
                && match kind {
                    Output => node.volume.is_some_and(|v| v <= ceiling) && node.mute.is_some(),
                    Input => node.mute.is_some() && (input_mute == Some(false) || node.mute == Some(true)),
                    _ => false,
                })
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::bigpicture) fn clear_default_if_fresh(&self, snapshot: &SettingsAudioSnapshot) -> Option<[&'static str; 2]> {
        let SettingsAudioEdit::FollowDefault { policy, ceiling, input_mute } = &self.edit else { return None; };
        let row = snapshot.matching(&self.target)?;
        let kind = self.target.kind;
        if snapshot.policy.as_ref() != Some(policy) || !policy.can_clear(kind)
            || !policy.includes(&self.target) || !row.is_default
            || snapshot.current(kind).map(|n| &n.target) != Some(&self.target)
            || kind == SettingsAudioKind::Input && row.mute != *input_mute
            || !Self::safe_clear_candidates(snapshot, policy, kind, *ceiling, *input_mute) {
            return None;
        }
        // The only two reset command forms. Never fall back to no ID, or a
        // name/number derived from a node, index, or user string.
        match kind {
            SettingsAudioKind::Output => Some(["clear-default", "0"]),
            SettingsAudioKind::Input => Some(["clear-default", "1"]),
            _ => None,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::bigpicture) fn command_if_fresh(&self, snapshot: &SettingsAudioSnapshot) -> Option<Vec<String>> {
        use SettingsAudioEdit::*;
        use SettingsAudioKind::*;
        let row = snapshot.matching(&self.target)?;
        let index = row.target.index.to_string();
        let args = match (&self.edit, self.target.kind) {
            (Gain { was, to, muted }, kind @ (Output | Input | Stream))
                if was != to && *to <= MAX_VOLUME_PCT && row.volume == Some(*was)
                    && row.mute == Some(*muted) && snapshot.matches_level_target(&self.target) =>
            {
                let verb = match kind {
                    Output => "set-sink-volume",
                    Input => "set-source-volume",
                    Stream => "set-sink-input-volume",
                    Card => return None,
                };
                vec![verb.to_owned(), index, format!("{to}%")]
            }
            (Mute { was, to }, kind @ (Input | Stream))
                if was != to && row.mute == Some(*was)
                    && (kind == Stream || *to) && snapshot.matches_level_target(&self.target) =>
            {
                let verb = if kind == Input { "set-source-mute" } else { "set-sink-input-mute" };
                vec![verb.to_owned(), index, if *to { "1" } else { "0" }.to_owned()]
            }
            (Route { previous } | Pin { previous, .. }, kind @ (Output | Input))
                if previous.as_ref() == snapshot.current(kind).map(|row| &row.target)
                    && match &self.edit {
                        Pin { policy, ceiling, input_mute, .. } => snapshot.policy.as_ref() == Some(policy)
                            && previous.as_ref().is_some_and(|p| policy.includes(p)) && policy.includes(&row.target)
                            && policy.configured[SettingsRoutePolicy::index(kind)?].as_deref() != Some(row.target.name.as_str())
                            && (kind != Input || input_mute.is_some() && row.mute == *input_mute)
                            && (kind != Output || row.volume.is_some_and(|v| v <= *ceiling)),
                        _ => !row.is_default,
                    } && !row.target.name.is_empty()
                    && (kind == Output || snapshot.captures_idle == Some(true)
                        && (row.mute == Some(true) || (row.mute == Some(false)
                            && snapshot.current(Input).and_then(|previous| previous.mute) == Some(false)))) =>
            {
                let verb = if kind == Input { "set-default-source" } else { "set-default-sink" };
                // pactl's default-device commands accept an internal name, not an index.
                // Verify that this peer supplied exactly one such name before using it.
                if snapshot.nodes.iter().filter(|node| node.target.kind == kind
                    && node.target.name == row.target.name).count() != 1
                    || row.target.name.starts_with(['-', '@']) {
                    return None;
                }
                vec![verb.to_owned(), row.target.name.clone()]
            }
            (Profile { was, to }, Card)
                if was != to && row.active_profile.as_ref() == Some(was)
                    && snapshot.captures_idle == Some(true)
                    && row.profiles.contains(to) && !to.starts_with(['-', '@']) =>
                vec!["set-card-profile".into(), index, to.clone()],
            _ => return None,
        };
        Some(args)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::bigpicture) fn confirmed(&self, snapshot: &SettingsAudioSnapshot) -> bool {
        if let SettingsAudioEdit::FollowDefault { policy, ceiling, input_mute } = &self.edit {
            let kind = self.target.kind;
            let Some(after) = snapshot.policy.as_ref() else { return false; };
            // A legitimate policy reset might resolve to a different node.
            // Never mistake merely selecting the old physical route for Auto.
            return self.target.server == snapshot.server && policy.clear_receipt(after, kind)
                && snapshot.current(kind).is_some_and(|row| after.includes(&row.target)
                    && snapshot.matching(&row.target).is_some())
                && Self::safe_clear_candidates(snapshot, after, kind, *ceiling, *input_mute);
        }
        let Some(row) = snapshot.matching(&self.target) else { return false; };
        match &self.edit {
            SettingsAudioEdit::Gain { was, to, muted } => was != to && *to <= MAX_VOLUME_PCT
                && row.volume == Some(*to) && row.mute == Some(*muted)
                && snapshot.matches_level_target(&self.target),
            SettingsAudioEdit::Mute { was, to } => was != to && row.mute == Some(*to)
                && (self.target.kind == SettingsAudioKind::Stream || self.target.kind == SettingsAudioKind::Input && *to)
                && snapshot.matches_level_target(&self.target),
            SettingsAudioEdit::Pin { policy, ceiling, input_mute, .. } => row.is_default
                && snapshot.current(self.target.kind).is_some_and(|node| node.target == self.target)
                && snapshot.policy.as_ref().is_some_and(|after| policy.pin_receipt(after, &row.target))
                && (self.target.kind != SettingsAudioKind::Input || snapshot.captures_idle == Some(true) && input_mute.is_some() && row.mute == *input_mute)
                && (self.target.kind != SettingsAudioKind::Output || row.volume.is_some_and(|v| v <= *ceiling)),
            SettingsAudioEdit::Route { .. } => row.is_default
                && snapshot.current(self.target.kind).is_some_and(|node| node.target == self.target),
            SettingsAudioEdit::Profile { to, .. } => row.active_profile.as_ref() == Some(to),
            SettingsAudioEdit::FollowDefault { .. } => false, // handled above
        }
    }
}

#[cfg(test)]
mod w13_settings_audio_receipts {
    use super::*;

    fn server(cookie: u32) -> SettingsAudioServer {
        SettingsAudioServer { cookie, socket_device: 1, socket_inode: 34 }
    }

    #[test]
    fn w53_m33f_settings_output_filters_mono_inlet_without_inventing_default() {
        const IN: &str = "aurora.accessibility.mono.19-4.in";
        let row = |index, serial, name, description, volume, mute| serde_json::json!({
            "index": index, "name":name, "description":description, "mute":mute,
            "volume":{"mono":{"value_percent":volume}}, "properties":{"object.serial":serial}
        });
        let physical = row(1, 11, "alsa_output.usb.synthetic", "Aurora Mono Audio", "44%", true);
        let inlet = row(2, 12, IN, "Aurora Mono Audio", "100%", false);
        let raw = serde_json::json!([physical.clone(), inlet.clone()]).to_string();
        let nodes = settings_audio_nodes(&raw, SettingsAudioKind::Output, server(5), Some(IN)).unwrap();
        assert_eq!(nodes.len(),1);
        assert!(!nodes[0].is_default && nodes[0].volume==Some(44) && nodes[0].mute==Some(true));
        let physical_default=settings_audio_nodes(&raw,SettingsAudioKind::Output,server(5),
            Some("alsa_output.usb.synthetic")).unwrap();
        assert!(physical_default[0].is_default);
        let mut colliding=inlet;
        colliding["index"]=serde_json::json!(1);
        let raw=serde_json::json!([physical,colliding]).to_string();
        let nodes=settings_audio_nodes(&raw,SettingsAudioKind::Output,server(5),
            Some("alsa_output.usb.synthetic")).unwrap();
        assert_eq!(nodes[0].target.serial,0);
        assert!(nodes[0].volume.is_none() && nodes[0].mute.is_none() && !nodes[0].is_default);
    }

    fn capture(cookie: u32, serial: u64, volume: &str) -> SettingsAudioSnapshot {
        let raw = format!(r#"[{{"index":44,"name":"same_input","description":"Same mic",
            "mute":true,"volume":{{"mono":{{"value_percent":"{volume}"}}}},
            "properties":{{"object.serial":"{serial}"}}}}]"#);
        SettingsAudioSnapshot { server: server(cookie), nodes: settings_audio_nodes(
            &raw, SettingsAudioKind::Input, server(cookie), Some("same_input"),
        ).unwrap(), captures_idle: Some(true), policy: None }
    }

    #[test]
    fn w40_same_endpoint_pin_requires_policy_transition_and_same_native_instance() {
        use serde_json::json;
        let make = |pin: bool, serial: u64, cookie: u64| {
            let mut snap = capture(1, serial, "30%");
            let mut meta = vec![json!({"subject":0, "key":"default.audio.source","value":{"name":"same_input"}})];
            let status = if pin {
                meta.push(json!({"subject":0,"key":"default.configured.audio.source","value":{"name":"same_input"}}));
                "Settings\n └─ Default Configured Devices:\n 1. Audio/Source same_input"
            } else { "Settings\n └─ Default Configured Devices:" };
            let raw = json!([
                {"type":"PipeWire:Interface:Core","id":0,"info":{"cookie":cookie}},
                {"type":"PipeWire:Interface:Client","id":8,"info":{"props":{"object.serial":20,"application.process.binary":"wireplumber"}}},
                {"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default","object.serial":21,"client.id":"8"},"metadata":meta},
                {"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"same_input","object.serial":serial,"media.class":"Audio/Source"}}}
            ]).to_string();
            assert!(settings_route_policy(raw.as_bytes(), "Settings", (2,3), &snap).is_none());
            snap.policy = settings_route_policy(raw.as_bytes(), status, (2,3), &snap);
            snap
        };
        let plain = make(false, 41, 501);
        let target = plain.nodes[0].target.clone();
        let pin = SettingsAudioRequest { target: target.clone(), edit: SettingsAudioEdit::Pin {
            previous: Some(target), policy: plain.policy.clone().unwrap(), ceiling: 100, input_mute: Some(true),
        }};
        assert_eq!(pin.command_if_fresh(&plain).unwrap(), ["set-default-source", "same_input"]);
        assert!(!pin.confirmed(&plain)); // Identical physical source, still Auto.
        let mut applied = make(true, 41, 501);
        assert!(pin.confirmed(&applied));
        assert!(pin.command_if_fresh(&applied).is_none());
        assert!(!pin.confirmed(&make(true, 42, 501))); // Replaced object, same name.
        assert!(!pin.confirmed(&make(true, 41, 502))); // Superseded native core.
        applied.policy.as_mut().unwrap().configured[0] = Some("different-sink".into());
        assert!(!pin.confirmed(&applied)); // Other direction changed.
        let mut busy = plain.clone();
        busy.captures_idle = None;
        assert!(pin.command_if_fresh(&busy).is_none());
        let mut unknown = plain;
        unknown.policy = None;
        assert!(pin.command_if_fresh(&unknown).is_none());
    }

    fn clear_fixture() -> SettingsAudioSnapshot {
        use SettingsAudioKind::*;
        let nodes = [(Output,"sink_a",41),(Output,"sink_b",42),(Input,"mic_a",43),(Input,"mic_b",44)]
            .into_iter().map(|(kind,name,serial)| SettingsAudioNode {
                target: SettingsAudioTarget { server:server(7),kind,index:serial as u32,serial,name:name.into() },
                label:name.into(),volume:Some(25),mute:Some(true),
                is_default:name.ends_with("_a"),active_profile:None,profiles:vec![],
            }).collect::<Vec<_>>();
        let policy = SettingsRoutePolicy {
            socket:(2,3),authority:(500,20,21),configured:[Some("sink_a".into()),Some("mic_a".into())],
            endpoints:nodes.iter().map(|n|(n.target.kind,n.target.name.clone(),n.target.serial)).collect(),
            clear_binary:None,clear_direction:[false;2],
        };
        let mut result = SettingsAudioSnapshot { server:server(7),nodes,captures_idle:Some(true),policy:Some(policy) };
        result.policy.as_mut().unwrap().observe_clear_capability(
            "Commands:\n  clear-default [ID]    Clears configured node",
            "Settings\n └─ Default Configured Devices:\n 0.  Audio/Sink sink_a\n 1. Audio/Source mic_a",
            (2,3,100,1,2,3,4));
        result
    }

    #[test]
    fn w52_m26s_gain_receipt_cannot_revive_after_disconnect_or_mute_change() {
        let origin = clear_fixture(); // muted sink_a (headset), sink_b (speaker)
        let request = SettingsAudioRequest {
            target: origin.nodes[0].target.clone(),
            edit: SettingsAudioEdit::Gain { was: 25, to: 40, muted: true },
        };
        let mut applied = origin.clone();
        applied.nodes[0].volume = Some(40);
        assert_eq!(request.command_if_fresh(&origin).unwrap(), ["set-sink-volume", "41", "40%"]);
        assert!(request.confirmed(&applied));
        let mut speaker = origin.clone();
        speaker.nodes[0].is_default = false;
        speaker.nodes[1].is_default = true;
        let mut absent = origin.clone();
        absent.nodes.remove(0);
        let mut replaced = applied.clone();
        replaced.nodes[0].target.serial += 100;
        let mut unmuted = applied.clone();
        unmuted.nodes[0].mute = Some(false);
        for incompatible in [speaker.clone(), absent, replaced, unmuted] {
            let mut fence = SettingsDeviceReceiptFence::default();
            assert!(fence.observe(&request, &origin, &origin, true));
            assert!(!fence.observe(&request, &origin, &incompatible, true));
            assert!(!fence.observe(&request, &origin, &applied, true));
        }
        let retry = SettingsAudioRequest {
            target: speaker.nodes[1].target.clone(),
            edit: SettingsAudioEdit::Gain { was: 25, to: 40, muted: true },
        };
        assert_eq!(retry.command_if_fresh(&speaker).unwrap(), ["set-sink-volume", "42", "40%"]);
        let mut recovered = speaker.clone();
        recovered.nodes[1].volume = Some(40);
        let mut fresh = SettingsDeviceReceiptFence::default();
        assert!(fresh.observe(&retry, &speaker, &speaker, true));
        assert!(fresh.observe(&retry, &speaker, &recovered, true) && retry.confirmed(&recovered));
        assert_eq!(recovered.nodes[1].mute, Some(true));
    }

    #[test]
    fn w52_m26s_selection_only_continuous_previous_to_requested_target() {
        let origin = clear_fixture();
        let request = SettingsAudioRequest {
            target: origin.nodes[1].target.clone(),
            edit: SettingsAudioEdit::Route { previous: Some(origin.nodes[0].target.clone()) },
        };
        assert_eq!(request.command_if_fresh(&origin).unwrap(), ["set-default-sink", "sink_b"]);
        let mut speaker = origin.clone();
        speaker.nodes[0].is_default = false;
        speaker.nodes[1].is_default = true;
        let mut normal = SettingsDeviceReceiptFence::default();
        assert!(normal.observe(&request, &origin, &origin, true));
        assert!(normal.observe(&request, &origin, &speaker, true) && request.confirmed(&speaker));
        assert!(!normal.observe(&request, &origin, &origin, true));
        assert!(!normal.observe(&request, &origin, &speaker, true));
        let mut missing = origin.clone();
        missing.nodes[0].is_default = false;
        let mut third = origin.clone();
        third.nodes[0].is_default = false;
        let mut other = origin.nodes[0].clone();
        other.target.index = 99;
        other.target.serial = 99;
        other.target.name = "third_sink".into();
        third.nodes.push(other);
        let mut changed_mute = speaker.clone();
        changed_mute.nodes[1].mute = Some(false);
        for incompatible in [missing, third, changed_mute] {
            let mut fence = SettingsDeviceReceiptFence::default();
            assert!(fence.observe(&request, &origin, &origin, true));
            assert!(!fence.observe(&request, &origin, &incompatible, true));
            assert!(!fence.observe(&request, &origin, &speaker, true));
        }
        let retry = SettingsAudioRequest {
            target: origin.nodes[0].target.clone(),
            edit: SettingsAudioEdit::Route { previous: Some(speaker.nodes[1].target.clone()) },
        };
        assert_eq!(retry.command_if_fresh(&speaker).unwrap(), ["set-default-sink", "sink_a"]);
        let mut fresh = SettingsDeviceReceiptFence::default();
        assert!(fresh.observe(&retry, &speaker, &speaker, true));
        assert!(fresh.observe(&retry, &speaker, &origin, true) && retry.confirmed(&origin));
        assert_eq!(origin.nodes[0].mute, Some(true));
    }

    #[test]
    fn w41_directional_default_exact_argv_only_when_capability_and_safety_are_proved() {
        use SettingsAudioKind::*;
        let snapshot = clear_fixture();
        let request = |kind| SettingsAudioRequest {
            target:snapshot.current(kind).unwrap().target.clone(),
            edit:SettingsAudioEdit::FollowDefault {
                policy:snapshot.policy.clone().unwrap(),ceiling:50,input_mute:Some(true),
            },
        };
        let output = request(Output);
        let input = request(Input);
        assert_eq!(output.clear_default_if_fresh(&snapshot),Some(["clear-default","0"]));
        assert_eq!(input.clear_default_if_fresh(&snapshot),Some(["clear-default","1"]));
        assert!(output.command_if_fresh(&snapshot).is_none());
        assert!(input.command_if_fresh(&snapshot).is_none()); // no pactl escape hatch
        let mut unavailable = snapshot.clone();
        let p = unavailable.policy.as_mut().unwrap();
        p.observe_clear_capability("Commands:\n clear-default","Settings\n Default Configured Devices:\n 0. Audio/Sink sink_a\n 1. Audio/Source mic_a",(2,3,100,1,2,3,4));
        assert!(!p.can_clear(Output) && !p.can_clear(Input)); // old/unknown CLI grammar
        p.observe_clear_capability("Commands:\n clear-default [ID]","Settings\n Default Configured Devices:\n 1. Audio/Sink sink_a\n 0. Audio/Source mic_a",(2,3,100,1,2,3,4));
        assert!(!p.can_clear(Output) && !p.can_clear(Input)); // wrong direction slots
        assert!(output.clear_default_if_fresh(&unavailable).is_none());
        let mut unsafe_out = snapshot.clone();
        unsafe_out.nodes[1].volume = Some(90);
        assert!(output.clear_default_if_fresh(&unsafe_out).is_none());
        unsafe_out.nodes[1].volume = None;
        assert!(output.clear_default_if_fresh(&unsafe_out).is_none());
        let mut unsafe_in = snapshot.clone();
        unsafe_in.nodes[3].mute = Some(false);
        assert!(input.clear_default_if_fresh(&unsafe_in).is_none());
        unsafe_in.nodes[3].mute = Some(true);
        unsafe_in.captures_idle = None;
        assert!(input.clear_default_if_fresh(&unsafe_in).is_none());
        let mut incomplete = snapshot.clone();
        incomplete.nodes.remove(1);
        assert!(output.clear_default_if_fresh(&incomplete).is_none());
        assert!(!output.confirmed(&snapshot) && !input.confirmed(&snapshot));
    }

    #[test]
    fn w41_directional_default_requires_same_instance_and_authoritative_auto_receipt() {
        use SettingsAudioKind::*;
        let start = clear_fixture();
        for (kind,index) in [(Output,0),(Input,1)] {
            let request = SettingsAudioRequest {
                target:start.current(kind).unwrap().target.clone(), edit:SettingsAudioEdit::FollowDefault {
                    policy:start.policy.clone().unwrap(),ceiling:50,input_mute:Some(true),
                },
            };
            let mut after = start.clone();
            let p = after.policy.as_mut().unwrap();
            p.configured[index] = None;
            p.clear_direction[index] = false;
            // A newly selected safe endpoint is a legitimate Auto result.
            after.nodes[index*2].is_default = false;
            after.nodes[index*2+1].is_default = true;
            assert!(request.confirmed(&after));
            assert!(request.clear_default_if_fresh(&after).is_none());
            let mut changed_other = after.clone();
            changed_other.policy.as_mut().unwrap().configured[1-index] = None;
            assert!(!request.confirmed(&changed_other));
            let mut stale = after.clone();
            stale.policy.as_mut().unwrap().authority.1 += 1;
            assert!(!request.confirmed(&stale));
            let mut changed_binary = after.clone();
            changed_binary.policy.as_mut().unwrap().clear_binary = None;
            assert!(!request.confirmed(&changed_binary));
            let mut changed_server = after.clone();
            changed_server.server.cookie += 1;
            assert!(!request.confirmed(&changed_server));
            let mut recycled = after.clone();
            recycled.nodes[index*2+1].target.serial += 100;
            assert!(!request.confirmed(&recycled));
        }
    }

    #[test]
    fn w13_audio_gain_rejects_recycled_index_and_server_or_mute_change() {
        let start = capture(1, 83, "30%");
        let target = start.nodes[0].target.clone();
        let request = SettingsAudioRequest { target, edit: SettingsAudioEdit::Gain { was: 30, to: 55, muted: true } };
        assert_eq!(request.command_if_fresh(&start).unwrap(), ["set-source-volume", "44", "55%"]);
        assert!(request.command_if_fresh(&capture(2, 83, "30%")).is_none());
        assert!(request.command_if_fresh(&capture(1, 84, "30%")).is_none());
        assert!(request.command_if_fresh(&capture(1, 83, "unknown")).is_none());
        assert!(!request.confirmed(&start));
        let mut after = capture(1, 83, "55%");
        assert!(request.confirmed(&after));
        after.nodes[0].mute = Some(false);
        assert!(!request.confirmed(&after));
        assert!(request.command_if_fresh(&after).is_none());
    }

    #[test]
    fn w13_audio_streams_keep_unknown_values_and_do_not_limit_inventory() {
        let raw = (0..7).map(|n| format!(r#"{{"index":{n},"properties":{{"object.serial":"{}",
            "application.name":"Same app"}},"mute":false}}"#, n + 50)).collect::<Vec<_>>().join(",");
        let nodes = settings_audio_nodes(&format!("[{raw}]"), SettingsAudioKind::Stream, server(1), None).unwrap();
        assert_eq!(nodes.len(), 7);
        assert!(nodes.iter().all(|row| row.volume.is_none()));
        assert_ne!(nodes[0].target.menu_key(), nodes[6].target.menu_key());
    }

    #[test]
    fn w13_audio_input_routes_do_not_import_monitor_or_open_a_live_capture() {
        let listed = r#"[
          {"index":17,"name":"left","mute":true,"properties":{"object.serial":"91"}},
          {"index":18,"name":"right","mute":true,"properties":{"object.serial":"92"}},
          {"index":19,"name":"system.monitor","mute":false,"properties":{"object.serial":"93"}}
        ]"#;
        let peer = server(1);
        let mut snap = SettingsAudioSnapshot {
            server: peer, nodes: settings_audio_nodes(listed, SettingsAudioKind::Input, peer, Some("left")).unwrap(),
            captures_idle: Some(true), policy: None,
        };
        assert_eq!(snap.nodes.len(), 2);
        let request = SettingsAudioRequest {
            target: snap.nodes[1].target.clone(),
            edit: SettingsAudioEdit::Route { previous: Some(snap.nodes[0].target.clone()) },
        };
        assert_eq!(request.command_if_fresh(&snap).unwrap(), ["set-default-source", "right"]);
        snap.captures_idle = Some(false);
        assert!(request.command_if_fresh(&snap).is_none());
        snap.captures_idle = Some(true);
        snap.nodes[1].mute = Some(false);
        assert!(request.command_if_fresh(&snap).is_none());
        let unmute = SettingsAudioRequest {
            target: snap.nodes[0].target.clone(), edit: SettingsAudioEdit::Mute { was: true, to: false },
        };
        assert!(unmute.command_if_fresh(&snap).is_none());
    }

    #[test]
    fn w13_audio_requires_real_pipewire_instance_and_unique_target() {
        assert_eq!(settings_audio_server_info("Server Name: PulseAudio (on PipeWire 1.4.5)\nCookie: 0034:ab25\nDefault Sink: a"),
            Some((0x0034ab25, Some("a"), None)));
        assert!(settings_audio_server_info("Server Name: PulseAudio\nCookie: 0034:ab25").is_none());
        assert!(settings_audio_server_info("Server Name: PipeWire\nCookie: 0034:ab25\nCookie: 1111:2222").is_none());
        let mut snap = capture(1, 83, "30%");
        let mut duplicate = snap.nodes[0].clone();
        duplicate.target.serial = 84;
        snap.nodes.push(duplicate);
        let request = SettingsAudioRequest { target: snap.nodes[0].target.clone(),
            edit: SettingsAudioEdit::Gain { was: 30, to: 31, muted: true } };
        assert!(request.command_if_fresh(&snap).is_none());
    }
}

#[cfg(test)]
#[test]
fn w33_shortcut_security_pid_is_not_the_client_pid_and_survives_invalid_receipts() {
    let input = |id, props: &str| format!("Sink Input #{id}\nSink: 9\nMute: no\nVolume: mono: 0 / 38% / 0 dB\nProperties:\n{props}");
    let rows = parse_pactl_list_sink_inputs(&format!("{}{}{}",
        input(1, "\t\tapplication.process.id = \"19\"\n\t\tobject.serial = \"74\"\n"),
        input(2, "\t\tapplication.process.id = \"20\"\n\t\tpipewire.sec.pid = \"21\"\n"),
        input(3, "\t\tpipewire.sec.pid = \"19\"\n\t\tpipewire.sec.pid = \"21\"\n\t\tobject.serial = \"76\"\n")));
    assert_eq!(rows[0].secure_pid, None);
    assert_eq!(rows[0].pulse_receipt.unwrap().process_pid, Some(19));
    assert_eq!(rows[0].pulse_receipt.unwrap().secure_pid, None);
    assert_eq!(rows[1].secure_pid, Some(21));
    assert!(rows[1].pulse_receipt.is_none());
    assert_eq!(rows[2].secure_pid, Some(0));
    assert_eq!(rows[2].pulse_receipt.unwrap().secure_pid, None);
    assert_eq!(rows[2].pulse_receipt.unwrap().process_pid, None);
}

#[cfg(test)]
mod w47_pulse_track_tests {
    use super::*;

    fn input(id: &str, game: u32, serials: &[&str], reversed: bool) -> String {
        let (left, right) = if reversed {
            ("49152 / 75%", "16384 / 25%")
        } else {
            ("16384 / 25%", "49152 / 75%")
        };
        let mute = if reversed { "yes" } else { "no" };
        let mut row = format!(
            "Sink Input #{id}\nSink: 9\nMute: {mute}\nChannel Map: front-left,front-right\n\
             Volume: front-left: {left} / 0 dB, front-right: {right} / 0 dB\nProperties:\n\
             \t\tsteam.app_id = \"{game}\"\n\t\tpipewire.sec.pid = \"19\"\n"
        );
        for serial in serials {
            row.push_str(&format!("\t\tobject.serial = \"{serial}\"\n"));
        }
        row
    }

    #[test]
    fn w52_auxiliary_playback_not_an_app_no_old_mute_on_reused_index() {
        let group = "aurora.accessibility.mono.313-4";
        let name = format!("{group}.out");
        let game = input("40", 100, &["74"], false);
        let media = input("41", 101, &["75"], true).replace("steam.app_id = \"101\"", "application.name = \"Aurora Mono Audio\"")
            .replace("pipewire.sec.pid = \"19\"", "pipewire.sec.pid = \"27\"");
        let helper = input("42", 102, &["76"], true)
            .replace("steam.app_id = \"102\"", &format!("node.name = \"{name}\"\n\t\tnode.group = \"{group}\""))
            .replace("pipewire.sec.pid = \"19\"", "pipewire.sec.pid = \"38\"");
        let mixed = format!("{helper}{game}{media}");
        let sample = parse_pulse_stream_sample(&mixed);
        assert_eq!(sample.streams.iter().map(|s| s.stream_id.as_str()).collect::<Vec<_>>(), ["40", "41"]);
        assert!(!sample.gains.contains_key("42"));
        assert_eq!(sample.streams[0].observed_pulse_mute(), Some(false));
        assert_eq!(sample.streams[1].observed_pulse_mute(), Some(true));
        assert_eq!(sample.gains["40"].command("40",60,100).unwrap().0.args, ["set-sink-input-volume","40","19661","58983"]);
        assert_eq!(sample.gains["41"].command("41",60,100).unwrap().0.args, ["set-sink-input-volume","41","58983","19661"]);
        let legacy = parse_pactl_list_sink_inputs(&mixed);
        assert_eq!(unique_game_playback_hint(&legacy,100).unwrap().serial, 74);

        // A competing helper identity cannot be removed to grant authority.
        let suspect = format!("{helper}\t\tsteam.app_id = \"100\"\n");
        let ambiguous = parse_pactl_list_sink_inputs(&format!("{suspect}{game}"));
        assert!(unique_game_playback_hint(&ambiguous,100).is_none());
        assert!(ambiguous[0].observed_pulse_mute().is_none());
        let pid_collision = helper.replace("pipewire.sec.pid = \"38\"", "pipewire.sec.pid = \"19\"");
        let same_pid = parse_pulse_stream_sample(&format!("{pid_collision}{game}"));
        assert_eq!(same_pid.streams.len(), 2);
        assert!(same_pid.streams[0].observed_pulse_volume().is_none());
        let torn = helper.replace("Sink Input #42", "Sink Input #40");
        let sample = parse_pulse_stream_sample(&format!("{game}{torn}{media}"));
        assert!(sample.streams.iter().find(|s| s.stream_id == "40").unwrap().pulse_receipt.is_none());
        assert_eq!(sample.gains.keys().map(String::as_str).collect::<Vec<_>>(), ["41"]);

        // After teardown, a real game can reuse the old helper's index; only
        // its current mute and channel vector survive, never the retired row.
        let moved = game.replace("Sink Input #40","Sink Input #42").replace("Sink: 9","Sink: 17");
        let latest = parse_pulse_stream_sample(&format!("{media}{moved}"));
        let hint = unique_game_playback_hint(&latest.streams,100).unwrap();
        assert_eq!((hint.stream,hint.sink,hint.serial), (42,17,74));
        assert_eq!(latest.streams[1].observed_pulse_mute(), Some(false));

    }

    #[test]
    fn w52_settings_mono_outlet_does_not_publish_gain_mute_or_hide_identity_collisions() {
        let group = "aurora.accessibility.mono.313-4";
        let name = format!("{group}.out");
        let jsonrow = |index:u32, serial:u64, node:&str, group:&str, muted:bool| serde_json::json!({
            "index":index,"sink":9,"client":31,"mute":muted,"description":"Aurora Mono Audio",
            "volume":{"front-left":{"value_percent":"25%"},"front-right":{"value_percent":"75%"}},
            "properties":{"object.serial":serial,"node.name":node,"node.group":group}
        });
        let peer = SettingsAudioServer { cookie:7, socket_device:1, socket_inode:2 };
        let parse = |v:serde_json::Value| settings_audio_nodes(&v.to_string(),SettingsAudioKind::Stream,peer,None).unwrap();
        let g = jsonrow(40,74,"real.game","apps",false);
        let m = jsonrow(41,75,&name,"unrelated.player",true); // same-looking name, different graph group
        let aux = jsonrow(42,76,&name,group,true);
        let settings = parse(serde_json::json!([aux,g,m]));
        assert_eq!(settings.iter().map(|r|(r.target.index,r.mute)).collect::<Vec<_>>(),[(40,Some(false)),(41,Some(true))]);
        for collision in [jsonrow(40,76,&name,group,true), jsonrow(42,74,&name,group,true)] {
            let settings = parse(serde_json::json!([g,collision,m]));
            assert_eq!((settings[0].volume,settings[0].mute),(None,None));
            assert_eq!((settings[1].volume,settings[1].mute),(Some(75),Some(true)));
        }
    }

    #[test]
    fn w47_conflicting_serials_revoke_all_claimants_but_not_other_tracks() {
        let first = input("40", 100, &["74"], false);
        let second = input("42", 102, &["75"], false);
        // A repeated identical property on one row is not a second claimant.
        let sibling = input("41", 101, &["76", "76"], true);
        for torn in [
            input("39", 99, &["74", "75"], false),
            input("39", 99, &["74", "malformed", "75"], false),
        ] {
            for raw in [
                format!("{first}{second}{torn}{sibling}"),
                format!("{torn}{sibling}{first}{second}"),
            ] {
                let sample = parse_pulse_stream_sample(&raw);
                assert_eq!(sample.streams.len(), 4);
                for id in ["39", "40", "42"] {
                    let row = sample.streams.iter().find(|row| row.stream_id == id).unwrap();
                    assert!(row.pulse_receipt.is_none(), "{id}");
                    assert_eq!(row.secure_pid, Some(19), "{id}");
                    assert!(!sample.gains.contains_key(id), "{id}");
                }
                let other = sample.streams.iter().find(|row| row.stream_id == "41").unwrap();
                assert_eq!(other.observed_pulse_volume(), Some(50));
                assert_eq!(other.observed_pulse_mute(), Some(true));
                let (cmd, _) = sample.gains["41"].command("41", 60, 100).unwrap();
                assert_eq!(cmd.args, ["set-sink-input-volume", "41", "58983", "19661"]);

                let legacy = parse_pactl_list_sink_inputs(&raw);
                assert!(unique_game_playback_hint(&legacy, 100).is_none());
                assert!(unique_game_playback_hint(&legacy, 102).is_none());
                assert!(unique_game_playback_hint(&legacy, 101).is_some());
            }
        }
    }

    #[test]
    fn w47_reused_input_indices_cannot_publish_gain_or_mute() {
        let first = input("40", 100, &["74"], false);
        let sibling = input("41", 102, &["76"], false);
        for id in ["40", "040"] {
            let second = input(id, 101, &["75"], true);
            let overflow = input("4294967296", 103, &["77"], false);
            let sentinel = input("4294967295", 104, &["78"], false);
            let noncanonical = input("043", 105, &["79"], false);
            for raw in [
                format!("{first}{second}{sibling}{overflow}{sentinel}{noncanonical}"),
                format!("{second}{first}{sibling}{noncanonical}{sentinel}{overflow}"),
            ] {
                let sample = parse_pulse_stream_sample(&raw);
                assert_eq!(sample.streams.len(), 6);
                assert_eq!(sample.gains.keys().map(String::as_str).collect::<Vec<_>>(), ["41"]);
                for row in &sample.streams {
                    let unaffected = row.stream_id == "41";
                    assert_eq!(row.observed_pulse_volume(), unaffected.then_some(50));
                    assert_eq!(row.observed_pulse_mute(), unaffected.then_some(false));
                }
                let legacy = parse_pactl_list_sink_inputs(&raw);
                for game in [100, 101, 103, 104, 105] {
                    assert!(unique_game_playback_hint(&legacy, game).is_none(), "{game}");
                }
                assert!(unique_game_playback_hint(&legacy, 102).is_some());
            }
        }
    }

    #[test]
    fn w52_stream_owner_conflicting_claims_do_not_publish_qam_levels() {
        let player = input("40", 101, &["74"], false);
        let sibling = input("41", 103, &["75"], true);
        for tag in ["102", "bad", "0", "4294967296"] {
            let raw = format!("{player}\t\tSteamAppId = \"{tag}\"\n{sibling}");
            let tracks = parse_pulse_stream_sample(&raw);
            assert_eq!(tracks.streams.len(), 2);
            let row = &tracks.streams[0];
            assert!(row.pulse_receipt.is_some());
            assert!(row.observed_pulse_volume().is_none() && row.observed_pulse_mute().is_none());
            assert!(!tracks.gains.contains_key("40"));
            assert_eq!(tracks.streams[1].observed_pulse_mute(), Some(true));
            assert!(tracks.gains["41"].command("41", 60, 100).is_some());
        }
        let raw = format!("{player}\t\tSteamAppId = \"101\"\n{sibling}");
        let valid = parse_pulse_stream_sample(&raw);
        assert_eq!(valid.streams[0].observed_pulse_volume(), Some(50));
        assert_eq!(valid.streams[0].observed_pulse_mute(), Some(false));
        assert!(valid.gains["40"].command("40", 60, 100).is_some());
    }

    #[test]
    fn w47_track_receipt_separates_same_pid_and_route_generations_from_levels() {
        let raw = format!(
            "{}{}",
            input("40", 100, &["74"], false),
            input("41", 100, &["75"], true)
        );
        let sample = parse_pulse_stream_sample(&raw);
        assert_eq!(sample.gains.len(), 2);
        let mut bound = sample.streams[0].pulse_receipt.unwrap();
        let owner = PulseTrackOwner {
            daemon_cookie: 11,
            process_start: 53,
            sink_serial: 90,
        };
        bound.track_owner = Some(owner);
        let mut sibling = sample.streams[1].pulse_receipt.unwrap();
        sibling.track_owner = Some(owner);
        assert_eq!(bound.process_pid, sibling.process_pid);
        assert!(!bound.same_track(sibling));

        let levels = PulseStreamReceipt { observed_gain: false, observed_mute: Some(true), ..bound };
        assert!(bound.same_track(levels));
        assert!(!bound.same_track(PulseStreamReceipt { sink: 10, ..bound }));
        for changed in [
            PulseTrackOwner { daemon_cookie: 12, ..owner },
            PulseTrackOwner { process_start: 54, ..owner },
            PulseTrackOwner { sink_serial: 91, ..owner },
        ] {
            assert!(!bound.same_track(PulseStreamReceipt { track_owner: Some(changed), ..bound }));
        }
    }
}

#[cfg(test)]
mod w52_device_volume_grace_tests {
    use super::*;
    use serde_json::{Value, json};

    const SERVER: SettingsAudioServer = SettingsAudioServer {
        cookie: 7,
        socket_device: 1,
        socket_inode: 2,
    };

    fn stream(index: u32, serial: u64, sink: u32, client: u32, pid: u32) -> Value {
        json!({
            "index": index, "sink": sink, "client": client, "mute": false,
            "volume": {"mono": {"value_percent": "50%"}},
            "properties": {
                "application.name": "Player", "object.serial": serial, "pipewire.sec.pid": pid,
            },
        })
    }

    fn snapshot(rows: &[Value], server: SettingsAudioServer) -> SettingsAudioSnapshot {
        SettingsAudioSnapshot {
            server,
            nodes: settings_audio_nodes(
                &serde_json::to_string(rows).unwrap(), SettingsAudioKind::Stream, server, None,
            ).unwrap(),
            captures_idle: None,
            policy: None,
        }
    }

    #[test]
    fn w52_device_grace_pending_levels_never_rebind_after_exit_or_route_change() {
        let a = stream(40, 74, 9, 31, 19);
        let b = stream(41, 75, 9, 32, 20);
        let before = snapshot(&[a.clone(), b.clone()], SERVER);
        let target = before.nodes[0].target.clone();
        let gain = SettingsAudioRequest {
            target: target.clone(),
            edit: SettingsAudioEdit::Gain { was: 50, to: 60, muted: false },
        };
        let mute = SettingsAudioRequest {
            target,
            edit: SettingsAudioEdit::Mute { was: false, to: true },
        };
        assert_eq!(gain.command_if_fresh(&before).unwrap(), ["set-sink-input-volume", "40", "60%"]);
        assert_eq!(mute.command_if_fresh(&before).unwrap(), ["set-sink-input-mute", "40", "1"]);
        assert!(!gain.confirmed(&before) && !mute.confirmed(&before));

        let routes = [
            a.clone(),
            stream(40, 76, 9, 31, 19), // stream index recycled
            stream(40, 74, 17, 31, 19), // same stream now on other route
            stream(40, 74, 9, 33, 19), // replaced native client
            stream(40, 74, 9, 31, 29), // different process claim
        ];
        for (index, row) in routes.into_iter().enumerate() {
            let fresh = index == 0;
            let unchanged_levels = snapshot(&[row.clone(), b.clone()], SERVER);
            assert_eq!(gain.command_if_fresh(&unchanged_levels).is_some(), fresh);
            assert_eq!(mute.command_if_fresh(&unchanged_levels).is_some(), fresh);
            let mut louder = row.clone();
            louder["volume"]["mono"]["value_percent"] = json!("60%");
            let mut muted = row;
            muted["mute"] = json!(true);
            assert_eq!(gain.confirmed(&snapshot(&[louder, b.clone()], SERVER)), fresh);
            assert_eq!(mute.confirmed(&snapshot(&[muted, b.clone()], SERVER)), fresh);
        }
        let gone = snapshot(&[b], SERVER);
        assert!(mute.command_if_fresh(&gone).is_none() && !mute.confirmed(&gone));
        assert!(gain.command_if_fresh(&gone).is_none() && !gain.confirmed(&gone));
        let restarted = snapshot(&[a], SettingsAudioServer { socket_inode: 3, ..SERVER });
        assert!(mute.command_if_fresh(&restarted).is_none());
        assert!(gain.command_if_fresh(&restarted).is_none());
    }

    #[test]
    fn m45e_stream_level_readback_cannot_revive_after_identity_gap() {
        let a = stream(40, 74, 9, 31, 19);
        let b = stream(40, 75, 9, 31, 19); // same index, app label, client and sink
        let sibling = stream(41, 76, 9, 31, 19);
        let drawn = snapshot(&[a.clone(), sibling.clone()], SERVER);
        let reordered = snapshot(&[sibling.clone(), a.clone()], SERVER);
        let replacement = snapshot(&[b.clone(), sibling.clone()], SERVER);
        let mut handoff = a.clone();
        handoff["properties"]["steam.app_id"] = json!(123);
        let mut louder = a.clone();
        louder["volume"]["mono"]["value_percent"] = json!("60%");
        let mut muted = a.clone();
        muted["mute"] = json!(true);

        for (edit, result, args) in [
            (SettingsAudioEdit::Gain { was: 50, to: 60, muted: false }, louder,
                ["set-sink-input-volume", "40", "60%"]),
            (SettingsAudioEdit::Mute { was: false, to: true }, muted,
                ["set-sink-input-mute", "40", "1"]),
        ] {
            let request = SettingsAudioRequest { target: drawn.nodes[0].target.clone(), edit };
            let returned = snapshot(&[result.clone(), sibling.clone()], SERVER);
            assert_eq!(request.command_if_fresh(&drawn).unwrap(), args);
            assert!(!request.confirmed(&reordered));
            assert!(request.confirmed(&returned), "the late value alone looks like success");

            for gap in [
                snapshot(std::slice::from_ref(&sibling), SERVER),
                replacement.clone(),
                snapshot(std::slice::from_ref(&handoff), SERVER),
                snapshot(&[a.clone(), b.clone()], SERVER),
            ] {
                let mut fence = SettingsDeviceReceiptFence::default();
                assert!(fence.observe(&request, &drawn, &reordered, true));
                assert!(request.command_if_fresh(&gap).is_none() && !request.confirmed(&gap));
                assert!(!fence.observe(&request, &drawn, &gap, true),
                    "loss or replacement of the gesture's exact track must retire its receipt");
                assert!(!fence.observe(&request, &drawn, &returned, true));
            }

            // The replacement's own displayed values and a new, explicitly
            // selected request remain usable; retirement is per gesture.
            let row = &replacement.nodes[0];
            assert_ne!(row.target.menu_key(), request.target.menu_key());
            assert_eq!((row.volume, row.mute), (Some(50), Some(false)));
            let selected = SettingsAudioRequest { target: row.target.clone(), edit: request.edit.clone() };
            assert_eq!(selected.command_if_fresh(&replacement).unwrap(), args);
            let mut acknowledged = b.clone();
            acknowledged["volume"] = result["volume"].clone();
            acknowledged["mute"] = result["mute"].clone();
            let after = snapshot(&[sibling.clone(), acknowledged], SERVER);
            let mut fresh = SettingsDeviceReceiptFence::default();
            assert!(fresh.observe(&selected, &replacement, &replacement, true));
            assert!(!selected.confirmed(&replacement));
            assert!(fresh.observe(&selected, &replacement, &after, true));
            assert!(selected.confirmed(&after));
            assert!(!request.confirmed(&after));
        }
    }

    #[test]
    fn m45e_stream_readback_requires_evidence_for_the_requested_control() {
        let a = stream(40, 74, 9, 31, 19);
        let before = snapshot(std::slice::from_ref(&a), SERVER);
        let target = before.nodes[0].target.clone();
        let gain = SettingsAudioRequest { target: target.clone(),
            edit: SettingsAudioEdit::Gain { was: 50, to: 60, muted: false } };
        let mute = SettingsAudioRequest { target,
            edit: SettingsAudioEdit::Mute { was: false, to: true } };
        let mut converging = a.clone();
        converging["volume"]["mono"]["value_percent"] = json!("55%");
        let mut no_gain = a.clone();
        no_gain.as_object_mut().unwrap().remove("volume");
        let mut no_mute = a.clone();
        no_mute.as_object_mut().unwrap().remove("mute");
        let mut changed_mute = a;
        changed_mute["mute"] = json!(true);

        for (row, gain_live, mute_live) in [
            (converging, true, true), (no_gain, false, true),
            (no_mute, false, false), (changed_mute, false, true),
        ] {
            let current = snapshot(&[row], SERVER);
            for (request, live) in [(&gain, gain_live), (&mute, mute_live)] {
                let mut fence = SettingsDeviceReceiptFence::default();
                assert!(fence.observe(request, &before, &before, true));
                assert_eq!(fence.observe(request, &before, &current, true), live);
                assert_eq!(fence.observe(request, &before, &before, true), live);
            }
        }
    }

    #[test]
    fn w52_device_grace_ambiguous_or_incomplete_rows_do_not_display_old_mute() {
        let a = stream(40, 74, 9, 31, 19);
        let sibling = stream(41, 75, 9, 32, 20);
        let before = snapshot(&[a.clone()], SERVER);
        let request = SettingsAudioRequest {
            target: before.nodes[0].target.clone(),
            edit: SettingsAudioEdit::Mute { was: false, to: true },
        };
        let mut incomplete = a.clone();
        incomplete["sink"] = json!(u32::MAX);
        incomplete["mute"] = json!(true);
        let mut invalid_pid = a.clone();
        invalid_pid["properties"]["pipewire.sec.pid"] = json!("invalid");
        for rows in [
            vec![a.clone(), stream(40, 76, 17, 33, 29)],
            vec![stream(42, 74, 17, 33, 29), a.clone()],
            vec![incomplete],
            vec![invalid_pid],
        ] {
            let count = rows.len();
            let mut rows = rows;
            rows.push(sibling.clone());
            let current = snapshot(&rows, SERVER);
            assert_eq!(current.nodes.len(), rows.len());
            assert!(current.nodes[..count].iter().all(|row|
                row.volume.is_none() && row.mute.is_none() && row.target.name.is_empty()));
            assert_eq!((current.nodes[count].volume, current.nodes[count].mute), (Some(50), Some(false)));
            assert!(request.command_if_fresh(&current).is_none());
            assert!(!request.confirmed(&current));
        }
    }

    #[test]
    fn w52_stream_owner_shared_host_handoff_retires_queued_gain_and_mute() {
        let mut original = stream(40, 74, 9, 31, 19);
        original["properties"]["steam.app_id"] = json!("101");
        let current = snapshot(&[original.clone()], SERVER);
        let target = current.nodes[0].target.clone();
        let gain = SettingsAudioRequest { target: target.clone(),
            edit: SettingsAudioEdit::Gain { was: 50, to: 60, muted: false } };
        let mute = SettingsAudioRequest { target,
            edit: SettingsAudioEdit::Mute { was: false, to: true } };

        // Equivalent aliases and harmless title changes keep the same native owner.
        let mut same = original.clone();
        same["properties"].as_object_mut().unwrap().remove("steam.app_id");
        same["properties"]["SteamAppId"] = json!(101);
        same["properties"]["application.steam_app_id"] = json!("101");
        same["properties"]["application.name"] = json!("Renamed player");
        let exact = snapshot(&[same.clone()], SERVER);
        assert_eq!(gain.command_if_fresh(&exact).unwrap(), ["set-sink-input-volume", "40", "60%"]);
        assert_eq!(mute.command_if_fresh(&exact).unwrap(), ["set-sink-input-mute", "40", "1"]);

        let mut next = original.clone();
        next["properties"]["steam.app_id"] = json!(102);
        let mut absent = original.clone();
        absent["properties"].as_object_mut().unwrap().remove("steam.app_id");
        let mut switched = original.clone();
        switched["sink"] = json!(17);
        let mut restarted = original.clone();
        restarted["properties"]["object.serial"] = json!(75);
        for (mut row, valid) in [(same, true), (next, false), (absent, false),
                                  (switched, false), (restarted, false)] {
            let fresh = snapshot(&[row.clone()], SERVER);
            assert_eq!(fresh.nodes[0].target.menu_key() == gain.target.menu_key(), valid);
            assert_eq!(gain.command_if_fresh(&fresh).is_some(), valid);
            assert_eq!(mute.command_if_fresh(&fresh).is_some(), valid);
            row["volume"]["mono"]["value_percent"] = json!("60%");
            assert_eq!(gain.confirmed(&snapshot(&[row.clone()], SERVER)), valid);
            row["mute"] = json!(true);
            assert_eq!(mute.confirmed(&snapshot(&[row], SERVER)), valid);
        }
    }

    #[test]
    fn w52_stream_owner_bad_claim_is_display_only_and_does_not_hide_sibling() {
        let mut bad = stream(40, 74, 9, 31, 19);
        bad["description"] = json!("\u{7} ");
        bad["properties"]["steam.app_id"] = json!(101);
        let mut sibling = stream(41, 75, 17, 32, 20);
        sibling["properties"]["application.name"] = json!(" ");
        sibling["properties"]["application.process.binary"] = json!("game-bin");
        for conflict in [json!(102), json!("bad"), json!(0), json!(4294967296_u64), Value::Null] {
            bad["properties"]["SteamAppId"] = conflict;
            let rows = snapshot(&[bad.clone(), sibling.clone()], SERVER);
            let a = &rows.nodes[0];
            let b = &rows.nodes[1];
            assert_eq!(a.label, "Player");
            assert!(a.target.name.is_empty() && a.volume.is_none() && a.mute.is_none());
            assert_eq!((&*b.label, b.volume, b.mute), ("game-bin", Some(50), Some(false)));
            let request = SettingsAudioRequest { target: b.target.clone(),
                edit: SettingsAudioEdit::Mute { was: false, to: true } };
            assert_eq!(request.command_if_fresh(&rows).unwrap(), ["set-sink-input-mute", "41", "1"]);
        }
    }

    #[test]
    fn w52_device_grace_default_readback_rejects_torn_or_replaced_selection() {
        let raw = r#"[
            {"index":9,"name":"internal-output","mute":false,"properties":{"object.serial":100},
             "volume":{"mono":{"value_percent":"50%"}}},
            {"index":17,"name":"usb-output","mute":false,"properties":{"object.serial":101},
             "volume":{"mono":{"value_percent":"50%"}}}
        ]"#;
        let output = SettingsAudioKind::Output;
        let parse = |default| SettingsAudioSnapshot {
            server: SERVER,
            nodes: settings_audio_nodes(raw, output, SERVER, default).unwrap(),
            captures_idle: None,
            policy: None,
        };
        let exact = parse(Some("internal-output"));
        let request = SettingsAudioRequest {
            target: exact.current(output).unwrap().target.clone(),
            edit: SettingsAudioEdit::Gain { was: 50, to: 60, muted: false },
        };
        assert_eq!(request.command_if_fresh(&exact).unwrap(), ["set-sink-volume", "9", "60%"]);
        let switched = parse(Some("usb-output"));
        assert!(request.command_if_fresh(&switched).is_none());
        let mut after = exact.clone();
        after.nodes[0].volume = Some(60);
        assert!(request.confirmed(&after));
        let mut rebound = after.clone();
        rebound.nodes[0].target.serial += 2;
        assert!(!request.confirmed(&rebound));
        let mut ambiguous = exact.clone();
        ambiguous.nodes[1].is_default = true;
        assert!(request.command_if_fresh(&ambiguous).is_none());
        after.nodes[1].is_default = true;
        assert!(!request.confirmed(&after));
    }

    #[test]
    fn w52_device_grace_conflicting_process_levels_remain_unknown() {
        let input = |id, serial, process: &str| format!(
            "Sink Input #{id}\nSink: 9\nMute: yes\nChannel Map: mono\n\
             Volume: mono: 32768 / 50% / 0 dB\nProperties:\n\
             \t\tapplication.name = \"Player\"\n\t\tobject.serial = \"{serial}\"\n{process}\n"
        );
        let clean = input(41, 75, "\t\tpipewire.sec.pid = \"20\"");
        for process in [
            "\t\tpipewire.sec.pid = \"19\"\n\t\tpipewire.sec.pid = \"29\"",
            "\t\tapplication.process.id = \"19\"\n\t\tapplication.process.id = \"29\"",
        ] {
            let raw = format!("{}{}", input(40, 74, process), clean);
            let sample = parse_pulse_stream_sample(&raw);
            let ambiguous = &sample.streams[0];
            assert!(ambiguous.pulse_receipt.is_some(), "identity still competes");
            assert!(ambiguous.observed_pulse_mute().is_none());
            assert!(ambiguous.observed_pulse_volume().is_none());
            assert!(!sample.gains.contains_key("40"));
            assert_eq!(sample.streams[1].observed_pulse_mute(), Some(true));
            assert_eq!(sample.streams[1].observed_pulse_volume(), Some(50));
            assert!(sample.gains.contains_key("41"));
        }
    }
}
