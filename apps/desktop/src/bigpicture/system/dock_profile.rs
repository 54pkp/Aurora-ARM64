//! Stage-2 Steam Game Mode Docked / External Display Profile Manager.
//!
//! Models the active handheld (`DSI-1`, `1920x1080@120Hz`, built-in speaker audio)
//! and docked external display output plan surfaced in Settings -> Display,
//! backed by read-only `/sys/class/drm/card*-{DP,HDMI}*/status` + Sway
//! `GET_OUTPUTS` hotplug probing and atomic `$XDG_CONFIG_HOME/aurora/dock-profiles.json`
//! persistence.
//!
//! Safety redline:
//! - `ALLOW_USERLAND_DPMS_TOGGLE` is strictly `false`: never toggle DPMS or
//!   disable `DSI-1` from userland (`ZERO_PANEL_DPU_ERRORS`).
//! - Never strip or overwrite Auto-HDR preservation flags across hotplug transitions.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Hard hardware redline: userland must NEVER toggle DPMS on Odin 3 `DSI-1`.
pub(crate) const ALLOW_USERLAND_DPMS_TOGGLE: bool = false;

/// Default internal handheld display connector (Odin handheld DSI panel).
pub(crate) const HANDHELD_CONNECTOR: &str = "DSI-1";
/// Default handheld panel width in pixels.
pub(crate) const HANDHELD_DEFAULT_WIDTH: u32 = 1920;
/// Default handheld panel height in pixels.
pub(crate) const HANDHELD_DEFAULT_HEIGHT: u32 = 1080;
/// High-refresh handheld panel rate in Hz.
pub(crate) const HANDHELD_REFRESH_120_HZ: u32 = 120;
/// Default external display fallback refresh rate in Hz.
pub(crate) const EXTERNAL_DEFAULT_REFRESH_HZ: u32 = 60;
/// Default handheld built-in speaker audio sink identifier.
pub(crate) const HANDHELD_DEFAULT_AUDIO_SINK: &str = "built-in-speakers";
/// Aurora-local dock profile persistence filename (`$XDG_CONFIG_HOME/aurora/dock-profiles.json`).
pub(crate) const DOCK_PROFILES_FILENAME: &str = "dock-profiles.json";

const MAX_DOCK_PROFILE_BYTES: u64 = 64 * 1024;

// W24 physical output mode protocol. Keep exact millihertz separate from the
// historical profile's rounded presentation-only DisplayMode.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use crate::odin_sway::output_mode::{Mode as OutputMode, Phase as ModePhase, Snapshot as ModeSnapshot};

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OutputMode { pub(crate) width: u32, pub(crate) height: u32, pub(crate) mhz: u32 }
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModePhase { Unavailable, Idle, Applying, Preview, Confirmed, Reverted, Failed }
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModeSnapshot {
    pub(crate) generation: u64,
    pub(crate) connector: String,
    pub(crate) current: Option<OutputMode>,
    pub(crate) modes: Vec<OutputMode>,
    pub(crate) automatic: bool,
    pub(crate) ticket: Option<u64>,
    pub(crate) phase: ModePhase,
    pub(crate) remaining_ms: u32,
    pub(crate) detail: String,
}

fn unavailable_mode_snapshot(detail: &str) -> ModeSnapshot {
    ModeSnapshot { generation: 0, connector: String::new(), current: None, modes: Vec::new(), automatic: false,
        ticket: None, phase: ModePhase::Unavailable, remaining_ms: 0, detail: detail.into() }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ExactOutputMode { width: u32, height: u32, mhz: u32 }
impl From<OutputMode> for ExactOutputMode {
    fn from(mode: OutputMode) -> Self { Self { width: mode.width, height: mode.height, mhz: mode.mhz } }
}
impl From<ExactOutputMode> for OutputMode {
    fn from(mode: ExactOutputMode) -> Self { Self { width: mode.width, height: mode.height, mhz: mode.mhz } }
}

/// Only confirmed, read-back mode choices are persisted. A pending ticket,
/// inferred preferred mode or rounded-Hz legacy profile is never a record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ConfirmedOutputMode {
    generation: u64, connector: String, mode: ExactOutputMode, automatic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
}

/// The exact candidate is durably saved before FINALIZE, retaining the old
/// confirmed preference until the guardian's final same-ticket receipt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct PendingModeSave { ticket: u64, previous: Option<ConfirmedOutputMode>, candidate: ConfirmedOutputMode }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn mode_save_finalized(journal: &PendingModeSave, snap: &ModeSnapshot) -> bool {
    snap.phase == ModePhase::Confirmed && snap.remaining_ms == 0 && snap.ticket == Some(journal.ticket)
        && journal.candidate.matches_current(snap) && snap.automatic == journal.candidate.automatic
}

/// An intention, not an applied preference. Only the private guardian's
/// finalized scale ticket in the reserved post-apply generation promotes it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct PendingScaleSave {
    ticket:u64, generation:u64, source_generation:u64, mode:ExactOutputMode,
    previous:ActiveOutputPlan, profile:Option<SavedDisplayProfile>, wanted:ScalingMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk_active_plan: Option<ActiveOutputPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk_active_owner: Option<String>,
}
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl PendingScaleSave {
    fn final_receipt(&self, snap:&ModeSnapshot) -> bool {
        self.ticket!=0 && self.source_generation!=0 && self.generation!=0 &&
            self.generation!=self.source_generation && snap.generation==self.generation &&
            snap.ticket==Some(self.ticket) && snap.phase==ModePhase::Idle && snap.remaining_ms==0 &&
            self.previous.managed_image_connector()==Some(snap.connector.as_str()) &&
            snap.current==Some(self.mode.into()) && snap.modes.contains(&self.mode.into())
    }
}
impl ConfirmedOutputMode {
    fn matches_current(&self, snap: &ModeSnapshot) -> bool {
        let mode = OutputMode::from(self.mode);
        self.generation != 0 && self.generation == snap.generation && self.connector == snap.connector
            && is_external_connector_name(&snap.connector) && snap.current == Some(mode) && snap.modes.contains(&mode)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug)]
struct ModeTransaction {
    generation: u64, connector: String, ticket: u64,
    owner: Option<String>,
    original: OutputMode, target: Option<OutputMode>,
    /// The entire advertised roster at the start of this preview. A still
    /// present original/target does not authorize a changed mode catalog.
    modes: Vec<OutputMode>,
    deadline: std::time::Instant, confirm_requested: bool, cancelled: bool,
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ModeTransaction {
    fn prepare(snap: &ModeSnapshot, generation: u64, target: Option<OutputMode>,
               now: std::time::Instant) -> Result<Self, String> {
        if generation == 0 || snap.generation != generation || !is_external_connector_name(&snap.connector)
            || !matches!(snap.phase, ModePhase::Idle | ModePhase::Confirmed | ModePhase::Reverted | ModePhase::Failed) {
            return Err("Current managed external output is not available".into());
        }
        let original = snap.current.filter(|mode| mode.width > 0 && mode.height > 0 && mode.mhz > 0
            && snap.modes.contains(mode)).ok_or("No exact supported rollback mode")?;
        if target.is_some_and(|mode| mode.width == 0 || mode.height == 0 || mode.mhz == 0 || !snap.modes.contains(&mode)) {
            return Err("Requested mode is not advertised on this output generation".into());
        }
        Ok(Self { generation, connector: snap.connector.clone(), ticket: 0, owner: None, original, target,
            modes: snap.modes.clone(),
            deadline: now + std::time::Duration::from_secs(15), confirm_requested: false, cancelled: false })
    }
    fn same_scope(&self, snap: &ModeSnapshot) -> bool {
        self.ticket != 0 && snap.ticket == Some(self.ticket) && snap.generation == self.generation
            && snap.connector == self.connector && is_external_connector_name(&snap.connector)
    }
    fn exact_target(&self, snap: &ModeSnapshot) -> Option<OutputMode> {
        if !self.same_scope(snap) || snap.automatic != self.target.is_none()
            || !snap.modes.contains(&self.original)
            || !same_exact_mode_roster(&self.modes, &snap.modes) { return None; }
        let actual = snap.current?;
        (actual.width > 0 && actual.height > 0 && actual.mhz > 0 && snap.modes.contains(&actual)
            && self.target.is_none_or(|requested| requested == actual)).then_some(actual)
    }
    fn may_confirm(&self, snap: &ModeSnapshot, now: std::time::Instant) -> bool {
        !self.confirm_requested && !self.cancelled && now < self.deadline && snap.remaining_ms > 0
            && snap.phase == ModePhase::Preview && self.exact_target(snap).is_some()
    }
    fn confirmed_record(&self, snap: &ModeSnapshot, now: std::time::Instant) -> Option<ConfirmedOutputMode> {
        if !self.confirm_requested || self.cancelled || now >= self.deadline || snap.remaining_ms == 0 || snap.phase != ModePhase::Confirmed { return None; }
        Some(ConfirmedOutputMode { generation: self.generation, connector: self.connector.clone(),
            mode: self.exact_target(snap)?.into(), automatic: self.target.is_none(), owner: self.owner.clone() })
    }
}

/// Resolution and refresh rate mode for a display.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub(crate) struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

impl DisplayMode {
    pub(crate) const HANDHELD_1080P_120: Self =
        Self::new(HANDHELD_DEFAULT_WIDTH, HANDHELD_DEFAULT_HEIGHT, HANDHELD_REFRESH_120_HZ);
    pub(crate) const EXTERNAL_1080P_60: Self =
        Self::new(HANDHELD_DEFAULT_WIDTH, HANDHELD_DEFAULT_HEIGHT, EXTERNAL_DEFAULT_REFRESH_HZ);

    pub(crate) const fn new(width: u32, height: u32, refresh_hz: u32) -> Self {
        Self { width, height, refresh_hz }
    }

    pub(crate) const fn is_valid(self) -> bool {
        self.width >= 320
            && self.width <= 7680
            && self.height >= 240
            && self.height <= 4320
            && self.refresh_hz >= 24
            && self.refresh_hz <= 240
    }
}

/// Scaling mode for Gamescope / Big Picture presentation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub(crate) enum ScalingMode {
    #[default]
    Auto,
    Integer,
    Fit,
    Fill,
    Stretch,
    Native,
}

impl ScalingMode {
    pub(crate) const ALL: [Self; 6] = [
        Self::Auto,
        Self::Integer,
        Self::Fit,
        Self::Fill,
        Self::Stretch,
        Self::Native,
    ];
}

/// Current operating mode of the dock profile state machine.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum DockMode {
    Handheld,
    Docked { connector_id: String },
}

/// Concrete display and audio configuration to apply for the current mode.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ActiveOutputPlan {
    pub mode_state: DockMode,
    pub connector_id: String,
    pub display_mode: DisplayMode,
    pub scaling: ScalingMode,
    pub audio_sink: String,
    /// Mirrors Auto-HDR preservation without modifying it.
    pub auto_hdr_preserved: bool,
}

impl ActiveOutputPlan {
    /// The managed image policy owns a connector only in the external dock
    /// route. Internal panel logical scale is not an independent image margin
    /// control, and must never be substituted for one.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn managed_image_connector(&self) -> Option<&str> {
        match &self.mode_state {
            DockMode::Docked { connector_id }
                if connector_id == &self.connector_id && is_external_connector_name(connector_id) =>
                Some(connector_id.as_str()),
            _ => None,
        }
    }

    fn default_handheld() -> Self {
        Self {
            mode_state: DockMode::Handheld,
            connector_id: HANDHELD_CONNECTOR.to_string(),
            display_mode: DisplayMode::HANDHELD_1080P_120,
            scaling: ScalingMode::Auto,
            audio_sink: HANDHELD_DEFAULT_AUDIO_SINK.to_string(),
            auto_hdr_preserved: false,
        }
    }
}

/// Per-connector saved display mode, scaling, and preferred PipeWire audio sink.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedDisplayProfile {
    pub connector_id: String,
    pub display_mode: DisplayMode,
    pub scaling: ScalingMode,
    pub audio_sink: String,
    pub auto_hdr_preserved: bool,
}

/// Read-only snapshot of an external DP/HDMI connector observed from DRM sysfs / Sway.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExternalDisplayProbe {
    pub connector_id: String,
    pub connected: bool,
    pub mode: Option<DisplayMode>,
    pub hdr_active: bool,
}

/// Manages active Handheld / Docked External Display output plan and per-display profiles.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DockStateMachine {
    active_plan: ActiveOutputPlan,
    handheld_plan: ActiveOutputPlan,
    saved_profiles: BTreeMap<String, SavedDisplayProfile>,
    // Legacy connector-name records remain intact, but managed selections
    // only consult a separately keyed, verified physical owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_profile_owner: Option<String>,
    confirmed_modes: BTreeMap<String, ConfirmedOutputMode>,
    pending_mode_save: Option<PendingModeSave>,
    #[serde(skip_serializing_if="Option::is_none")]
    pending_scale_save: Option<PendingScaleSave>,
}

fn profile_key(connector: &str, owner: Option<&str>) -> String {
    owner.map_or_else(|| connector.to_owned(), |owner| format!("owner:{owner}"))
}

fn valid_profile_owner(owner: &str) -> bool {
    owner.len() == 64 && owner.bytes().all(|c| c.is_ascii_hexdigit())
}

impl Default for DockStateMachine {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl DockStateMachine {
    pub(crate) fn with_defaults() -> Self {
        let handheld = ActiveOutputPlan::default_handheld();
        Self {
            active_plan: handheld.clone(),
            handheld_plan: handheld,
            saved_profiles: BTreeMap::new(),
            active_profile_owner: None,
            confirmed_modes: BTreeMap::new(),
            pending_mode_save: None,
            pending_scale_save: None,
        }
    }

    pub(crate) fn active_plan(&self) -> &ActiveOutputPlan {
        &self.active_plan
    }

    pub(crate) fn active_profile_owner(&self) -> Option<&str> {
        self.active_profile_owner.as_deref()
    }

    // Selection is driven by guardian proof, not the connector string or
    // the rounded timing. A new owner starts from its own observed mode.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn select_owned_profile(&mut self, probe: &ExternalDisplayProbe, owner: &str,
        mode: DisplayMode) -> bool {
        if !valid_profile_owner(owner) || !probe.connected ||
            !is_external_connector_name(&probe.connector_id) || !mode.is_valid() {
            return false;
        }
        let key = profile_key(&probe.connector_id, Some(owner));
        let profile = self.saved_profiles.entry(key).or_insert_with(|| SavedDisplayProfile {
            connector_id: probe.connector_id.clone(), display_mode: mode,
            scaling: ScalingMode::Auto,
            audio_sink: format!("hdmi-dp-{}", probe.connector_id.to_ascii_lowercase()),
            auto_hdr_preserved: false,
        });
        if profile.connector_id != probe.connector_id { return false; }
        if probe.hdr_active { profile.auto_hdr_preserved = true; }
        self.active_plan = ActiveOutputPlan {
            mode_state: DockMode::Docked { connector_id: probe.connector_id.clone() },
            connector_id: probe.connector_id.clone(), display_mode: mode,
            scaling: profile.scaling, audio_sink: profile.audio_sink.clone(),
            auto_hdr_preserved: profile.auto_hdr_preserved,
        };
        self.active_profile_owner = Some(owner.to_owned());
        true
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn select_owned_handheld(&mut self) {
        self.active_plan = self.handheld_plan.clone();
        self.active_profile_owner = None;
    }

    /// Resolve the Aurora-local dock profiles store path:
    /// `$XDG_CONFIG_HOME/aurora/dock-profiles.json`.
    pub(crate) fn default_store_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join("aurora").join(DOCK_PROFILES_FILENAME));
        }
        if let Some(base) = directories::BaseDirs::new() {
            return Some(base.config_dir().join("aurora").join(DOCK_PROFILES_FILENAME));
        }
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config").join("aurora").join(DOCK_PROFILES_FILENAME))
    }

    /// Strict bounded evidence reader for a confirmed preference transaction.
    fn read_confirmable_store(path: &Path) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind, Read};
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::with_defaults()),
            Err(err) => return Err(err),
        };
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_DOCK_PROFILE_BYTES {
            return Err(Error::new(ErrorKind::InvalidData, "invalid dock profile store"));
        }
        let mut raw = Vec::new();
        std::fs::File::open(path)?.take(MAX_DOCK_PROFILE_BYTES + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > MAX_DOCK_PROFILE_BYTES { return Err(Error::new(ErrorKind::InvalidData, "dock profile too large")); }
        serde_json::from_slice(&raw).map_err(|err| Error::new(ErrorKind::InvalidData, err))
    }

    /// Load a persisted [`DockStateMachine`] from `path`, falling back to defaults on error.
    pub(crate) fn load_from_path(path: &Path) -> Self {
        Self::read_confirmable_store(path).unwrap_or_else(|_| Self::with_defaults())
    }

    /// Load a persisted [`DockStateMachine`] from [`Self::default_store_path`].
    pub(crate) fn load_from_disk() -> Self {
        Self::default_store_path()
            .map(|p| Self::load_from_path(&p))
            .unwrap_or_else(Self::with_defaults)
    }

    /// Atomically persist and verify the same typed store; do not follow a
    /// pre-existing temporary pathname or replace a non-regular target.
    pub(crate) fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        if json.len() as u64 >= MAX_DOCK_PROFILE_BYTES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "dock profile too large"));
        }
        super::display_ergonomics::save_json_atomic_private(path, &format!("{json}\n"))?;
        if !std::fs::symlink_metadata(path)?.is_file() || &Self::read_confirmable_store(path)? != self {
            return Err(std::io::Error::other("dock profile readback differs"));
        }
        Ok(())
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn stage_mode_save(&mut self, ticket: u64, candidate: ConfirmedOutputMode) -> Result<(), String> {
        if ticket == 0 || self.pending_mode_save.is_some() || self.pending_scale_save.is_some() { return Err("Previous mode preference recovery pending".into()); }
        let previous = self.confirmed_modes.insert(profile_key(&candidate.connector, candidate.owner.as_deref()), candidate.clone());
        self.pending_mode_save = Some(PendingModeSave { ticket, previous, candidate });
        Ok(())
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn settle_mode_save(&mut self, journal: &PendingModeSave, finalized: bool) -> bool {
        if self.pending_mode_save.as_ref() != Some(journal) { return false; }
        // Do not overwrite a preference changed independently since staging.
        if self.confirmed_modes.get(&profile_key(&journal.candidate.connector, journal.candidate.owner.as_deref())) != Some(&journal.candidate) { return false; }
        if finalized {
            self.record_confirmed_mode(journal.candidate.clone());
        } else if let Some(previous) = journal.previous.as_ref() {
            self.confirmed_modes.insert(profile_key(&previous.connector, previous.owner.as_deref()), previous.clone());
        } else {
            self.confirmed_modes.remove(&profile_key(&journal.candidate.connector, journal.candidate.owner.as_deref()));
        }
        self.pending_mode_save = None;
        true
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn record_confirmed_mode(&mut self, record: ConfirmedOutputMode) {
        let exact = record.mode;
        let rounded = DisplayMode::new(exact.width, exact.height, exact.mhz.saturating_add(500) / 1000);
        if rounded.is_valid() {
            let key = profile_key(&record.connector, record.owner.as_deref());
            if let Some(profile) = self.saved_profiles.get_mut(&key) {
                profile.display_mode = rounded;
            } else if record.owner.is_some() {
                self.saved_profiles.insert(key, SavedDisplayProfile {
                    connector_id: record.connector.clone(), display_mode: rounded,
                    scaling: ScalingMode::Auto,
                    audio_sink: format!("hdmi-dp-{}", record.connector.to_ascii_lowercase()),
                    auto_hdr_preserved: false,
                });
            }
            if self.active_plan.connector_id == record.connector
                && self.active_profile_owner == record.owner
                && matches!(self.active_plan.mode_state, DockMode::Docked { .. }) {
                self.active_plan.display_mode = rounded;
            }
        }
        self.confirmed_modes.insert(profile_key(&record.connector, record.owner.as_deref()), record);
    }

    #[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
    fn settle_scale_save(&mut self, journal:&PendingScaleSave, snap:&ModeSnapshot) -> bool {
        if self.pending_scale_save.as_ref()!=Some(journal) {return false;}
        self.pending_scale_save=None;
        let expected_active = journal.disk_active_plan.as_ref().unwrap_or(&journal.previous);
        let key = profile_key(&journal.previous.connector_id, journal.owner.as_deref());
        if !journal.final_receipt(snap) || &self.active_plan!=expected_active ||
            self.active_profile_owner != journal.disk_active_owner ||
            self.saved_profiles.get(&key)!=journal.profile.as_ref() {
            return false;
        }
        // A scale receipt is not authority to copy active audio, HDR or a
        // rounded timing over separately saved profile fields.
        if journal.disk_active_plan.is_some() {
            self.active_plan = journal.previous.clone();
        }
        self.active_profile_owner = journal.owner.clone();
        if let Some(profile)=self.saved_profiles.get_mut(&key) {
            profile.scaling=journal.wanted;
            self.active_plan.scaling=journal.wanted;
        } else {self.set_active_scaling(journal.wanted);}
        true
    }

    /// Atomically persist the dock profiles to [`Self::default_store_path`].
    pub(crate) fn save_to_disk(&self) -> std::io::Result<()> {
        let path = Self::default_store_path().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "unable to resolve XDG config path for dock-profiles.json",
            )
        })?;
        self.save_to_path(&path)
    }

    /// Reconcile live external DP/HDMI probe results into a `Handheld <-> Docked` transition.
    ///
    /// Returns `Some(ActiveOutputPlan)` whenever the active plan changes. Strictly preserves
    /// `ALLOW_USERLAND_DPMS_TOGGLE == false` and never strips Auto-HDR flags.
    pub(crate) fn reconcile_hotplug(
        &mut self,
        probes: &[ExternalDisplayProbe],
    ) -> Option<ActiveOutputPlan> {
        debug_assert!(!ALLOW_USERLAND_DPMS_TOGGLE);
        self.active_profile_owner = None;
        let active_external = match &self.active_plan.mode_state {
            DockMode::Docked { connector_id }
                if connector_id == &self.active_plan.connector_id
                    && is_external_connector_name(connector_id) =>
            {
                Some(connector_id.as_str())
            }
            _ => None,
        };
        let connected = active_external
            .and_then(|current| {
                probes.iter().find(|p| {
                    p.connected
                        && is_external_connector_name(&p.connector_id)
                        && p.connector_id == current
                })
            })
            .or_else(|| {
                probes
                    .iter()
                    .find(|p| p.connected && is_external_connector_name(&p.connector_id))
            });

        match connected {
            Some(ext) => {
                if let DockMode::Docked { connector_id } = &self.active_plan.mode_state
                    && connector_id != &ext.connector_id
                    && is_external_connector_name(connector_id)
                {
                    self.saved_profiles.insert(
                        connector_id.clone(),
                        SavedDisplayProfile {
                            connector_id: connector_id.clone(),
                            display_mode: self.active_plan.display_mode,
                            scaling: self.active_plan.scaling,
                            audio_sink: self.active_plan.audio_sink.clone(),
                            auto_hdr_preserved: self.active_plan.auto_hdr_preserved,
                        },
                    );
                }
                let preserved_hdr = (self.active_plan.connector_id == ext.connector_id
                    && self.active_plan.auto_hdr_preserved)
                    || ext.hdr_active;
                let detected_mode = ext
                    .mode
                    .filter(|m| m.is_valid())
                    .unwrap_or(DisplayMode::EXTERNAL_1080P_60);

                let profile = self
                    .saved_profiles
                    .entry(ext.connector_id.clone())
                    .or_insert_with(|| SavedDisplayProfile {
                        connector_id: ext.connector_id.clone(),
                        display_mode: detected_mode,
                        scaling: ScalingMode::Auto,
                        audio_sink: format!("hdmi-dp-{}", ext.connector_id.to_ascii_lowercase()),
                        auto_hdr_preserved: preserved_hdr,
                    });
                if ext.hdr_active {
                    profile.auto_hdr_preserved = true;
                }
                if !profile.display_mode.is_valid() {
                    profile.display_mode = detected_mode;
                }
                let next = ActiveOutputPlan {
                    mode_state: DockMode::Docked {
                        connector_id: ext.connector_id.clone(),
                    },
                    connector_id: ext.connector_id.clone(),
                    display_mode: profile.display_mode,
                    scaling: profile.scaling,
                    audio_sink: profile.audio_sink.clone(),
                    auto_hdr_preserved: profile.auto_hdr_preserved || preserved_hdr,
                };
                if next != self.active_plan {
                    self.active_plan = next.clone();
                    Some(next)
                } else {
                    None
                }
            }
            None => {
                if let DockMode::Docked { connector_id } = &self.active_plan.mode_state {
                    self.saved_profiles.insert(
                        connector_id.clone(),
                        SavedDisplayProfile {
                            connector_id: connector_id.clone(),
                            display_mode: self.active_plan.display_mode,
                            scaling: self.active_plan.scaling,
                            audio_sink: self.active_plan.audio_sink.clone(),
                            auto_hdr_preserved: self.active_plan.auto_hdr_preserved,
                        },
                    );
                    let mut next = self.handheld_plan.clone();
                    next.mode_state = DockMode::Handheld;
                    next.connector_id = HANDHELD_CONNECTOR.to_string();
                    next.auto_hdr_preserved = self.handheld_plan.auto_hdr_preserved;
                    self.active_plan = next.clone();
                    Some(next)
                } else {
                    None
                }
            }
        }
    }

    /// Update the scaling mode of the active profile and persist it in the saved map.
    pub(crate) fn set_active_scaling(&mut self, scaling: ScalingMode) {
        self.active_plan.scaling = scaling;
        match &self.active_plan.mode_state {
            DockMode::Handheld => {
                self.handheld_plan.scaling = scaling;
            }
            DockMode::Docked { connector_id } => {
                self.saved_profiles.insert(
                    profile_key(connector_id, self.active_profile_owner.as_deref()),
                    SavedDisplayProfile {
                        connector_id: connector_id.clone(),
                        display_mode: self.active_plan.display_mode,
                        scaling,
                        audio_sink: self.active_plan.audio_sink.clone(),
                        auto_hdr_preserved: self.active_plan.auto_hdr_preserved,
                    },
                );
            }
        }
    }

    /// Update the preferred audio sink for the currently active profile (`Handheld` or `Docked`).
    pub(crate) fn set_preferred_audio_sink(&mut self, sink_id: impl Into<String>) {
        let sink = sink_id.into();
        if sink.trim().is_empty() {
            return;
        }
        self.active_plan.audio_sink = sink.clone();
        match &self.active_plan.mode_state {
            DockMode::Handheld => {
                self.handheld_plan.audio_sink = sink;
            }
            DockMode::Docked { connector_id } => {
                self.saved_profiles.insert(
                    profile_key(connector_id, self.active_profile_owner.as_deref()),
                    SavedDisplayProfile {
                        connector_id: connector_id.clone(),
                        display_mode: self.active_plan.display_mode,
                        scaling: self.active_plan.scaling,
                        audio_sink: sink,
                        auto_hdr_preserved: self.active_plan.auto_hdr_preserved,
                    },
                );
            }
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod managed_mode_adapter {
    use super::*;
    use crate::odin_sway::output_mode as backend;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub(super) struct Adapter {
        active: Option<ModeTransaction>,
        recovery_ready: bool,
        settled: Option<(u64, ConfirmedOutputMode)>,
        error: Option<(u64, u64, String)>,
        scale_edits: Vec<ScopedImageScale>,
        observed_identity: DockOutputIdentity,
    }
    pub(super) static STATE: Mutex<Adapter> = Mutex::new(Adapter {
        active: None, recovery_ready: false, settled: None, error: None, scale_edits: Vec::new(),
        observed_identity: DockOutputIdentity::new(),
    });


    fn journal_busy(journal: &PendingModeSave, snap: &ModeSnapshot) -> bool {
        snap.generation == journal.candidate.generation && snap.connector == journal.candidate.connector
            && snap.ticket == Some(journal.ticket)
            && (matches!(snap.phase, ModePhase::Applying | ModePhase::Preview)
                || snap.phase == ModePhase::Confirmed && snap.remaining_ms > 0)
    }

    /// Compare the same durable journal and candidate before restoring or
    /// clearing it; do not replace an independently changed store.
    fn settle_disk(path: &Path, journal: &PendingModeSave, committed: bool) -> Result<(), String> {
        let mut disk = DockStateMachine::read_confirmable_store(path).map_err(|e| e.to_string())?;
        if !disk.settle_mode_save(journal, committed) { return Err("Saved mode journal changed".into()); }
        disk.save_to_path(path).map_err(|e| e.to_string())
    }

    fn recover_disk(state: &mut Adapter, snap: &ModeSnapshot) -> Result<DockStateMachine, String> {
        let path = DockStateMachine::default_store_path().ok_or("Dock profile path unavailable")?;
        let mut disk = DockStateMachine::read_confirmable_store(&path).map_err(|e| e.to_string())?;
        if let Some(journal)=disk.pending_scale_save.clone() {
            if snap.generation==0 || snap.phase==ModePhase::Unavailable ||
                (snap.generation==journal.generation && snap.ticket==Some(journal.ticket) &&
                 (matches!(snap.phase,ModePhase::Preview|ModePhase::Applying) ||
                  snap.phase==ModePhase::Confirmed && snap.remaining_ms>0)) {
                state.recovery_ready=false;
                return Ok(disk);
            }
            // A reconnect, failed turn or independent edit discards only our
            // intention. No recovery path issues a display configuration.
            if journal.owner.as_ref().is_some_and(|owner| backend::profile_owner(snap).as_ref() == Some(owner)) {
                disk.settle_scale_save(&journal,snap);
            } else {
                // Old/unowned or replaced pending request: leave prior profile alone.
                disk.pending_scale_save = None;
            }
            disk.save_to_path(&path).map_err(|e|e.to_string())?;
        }
        if let Some(journal) = disk.pending_mode_save.clone() {
            // No old pending ticket is replayed. An active guardian must
            // settle first; only same-ticket FINALIZED can promote the save.
            if state.active.is_some() || snap.phase == ModePhase::Unavailable || snap.generation == 0 || journal_busy(&journal, snap) {
                state.recovery_ready = false;
                return Ok(disk);
            }
            let committed = journal.candidate.owner.as_ref().is_some_and(|owner| backend::profile_owner(snap).as_ref() == Some(owner)) && mode_save_finalized(&journal, snap);
            settle_disk(&path, &journal, committed)?;
            state.settled = committed.then_some((journal.ticket, journal.candidate));
            disk = DockStateMachine::read_confirmable_store(&path).map_err(|e| e.to_string())?;
        }
        if snap.phase == ModePhase::Confirmed && snap.remaining_ms == 0
            && let Some(ticket) = snap.ticket
            && let Some(owner) = backend::profile_owner(snap)
            && let Some(saved) = disk.confirmed_modes.get(&profile_key(&snap.connector, Some(&owner)))
            && saved.matches_current(snap) && saved.automatic == snap.automatic {
            state.settled = Some((ticket, saved.clone()));
        }
        state.recovery_ready = true;
        Ok(disk)
    }

    impl Adapter {
        pub(super) fn blocked(&self, snap: &ModeSnapshot) -> bool {
            self.active.is_some() || !self.recovery_ready || matches!(snap.phase, ModePhase::Unavailable | ModePhase::Applying | ModePhase::Preview)
                || snap.phase == ModePhase::Confirmed && snap.remaining_ms > 0
        }
        fn refresh_unconfirmed(&mut self, snap: &ModeSnapshot) {
            if let Some(txn) = self.active.as_ref().filter(|t| !t.confirm_requested) {
                if (txn.same_scope(snap) && matches!(snap.phase, ModePhase::Reverted | ModePhase::Failed))
                    || snap.generation != 0 && snap.generation != txn.generation
                    || Instant::now() >= txn.deadline {
                    self.active = None;
                }
            }
        }
        pub(super) fn recover_for_refresh(&mut self, snap: &ModeSnapshot) -> Result<DockStateMachine, String> {
            self.refresh_unconfirmed(snap);
            if self.active.is_some() { return Ok(DockStateMachine::load_from_disk()); }
            match recover_disk(self, snap) {
                Ok(disk) => Ok(disk),
                Err(err) => { self.recovery_ready = false; Err(err) }
            }
        }
        pub(super) fn observe_external_departure(&mut self, snap: &ModeSnapshot, outputs: Option<&serde_json::Value>) {
            self.observed_identity.observe_departure(snap, outputs);
        }
        pub(super) fn retain_observed_output(&mut self, receipt: &mut DockReceipt) {
            self.observed_identity.retain(receipt);
        }
        pub(super) fn take_scale_edit(&mut self, snap: &ModeSnapshot) -> Option<ScopedImageScale> {
            let queued = std::mem::take(&mut self.scale_edits);
            if self.blocked(snap) { return None; }
            queued.into_iter().rev().find(|edit| same_managed_mode(&edit.source, snap))
        }
    }

    pub(super) fn snapshot() -> ModeSnapshot {
        let mut snap = backend::snapshot();
        let Ok(mut state) = STATE.try_lock() else {
            if snap.phase == ModePhase::Confirmed {
                snap.phase = ModePhase::Applying; snap.detail = "Verifying mode preference save".into();
            }
            return snap;
        };
        state.refresh_unconfirmed(&snap);
        public_snapshot(&state, snap)
    }

    fn public_snapshot(state: &Adapter, mut snap: ModeSnapshot) -> ModeSnapshot {
        if state.observed_identity.retired(snap.generation) {
            return unavailable_mode_snapshot("External output disconnected; waiting for a new mode generation");
        }
        let success = state.settled.as_ref().is_some_and(|(ticket, saved)|
            snap.ticket == Some(*ticket) && saved.matches_current(&snap) && saved.automatic == snap.automatic);
        if snap.phase == ModePhase::Confirmed && (snap.remaining_ms > 0 || !success) {
            if state.active.is_some() || !state.recovery_ready || snap.remaining_ms > 0 {
                snap.phase = ModePhase::Applying; snap.detail = "Verifying mode preference save".into();
            } else {
                snap.phase = ModePhase::Idle; snap.ticket = None; snap.detail = "Previous mode receipt is not a current saved choice".into();
            }
        } else if state.active.as_ref().is_some_and(|txn| txn.confirm_requested && txn.same_scope(&snap))
            && matches!(snap.phase, ModePhase::Reverted | ModePhase::Failed) {
            snap.phase = ModePhase::Applying; snap.detail = "Restoring saved mode preference".into();
        }
        if let Some((generation, ticket, detail)) = state.error.as_ref() {
            if snap.generation == *generation && snap.ticket == Some(*ticket) {
                snap.detail = format!("{}; {detail}", snap.detail);
            }
        }
        snap
    }

    pub(super) fn begin(reviewed: &ModeSnapshot, target: Option<OutputMode>) -> Result<u64, String> {
        let mut state = STATE.try_lock().map_err(|_| "Dock settings transaction busy")?;
        let snap = backend::snapshot();
        state.refresh_unconfirmed(&snap);
        if state.blocked(&snap) { return Err("Dock settings transaction or preference recovery busy".into()); }
        // Compare the same public view the selector reviewed, under the
        // adapter mutex. The guardian separately rechecks its live generation.
        if !same_mode_review(reviewed, &public_snapshot(&state, snap.clone())) {
            return Err("External output changed since the mode selector opened".into());
        }
        let mut txn = ModeTransaction::prepare(&snap, reviewed.generation, target, Instant::now())?;
        txn.owner = Some(backend::profile_owner(&snap).ok_or("External profile owner unavailable")?);
        // Never let an earlier scaling edit run during this ticket.
        state.scale_edits.clear();
        let ticket = backend::begin(reviewed.generation, target)?;
        if ticket == 0 { return Err("Invalid output preview ticket".into()); }
        txn.ticket = ticket;
        state.active = Some(txn); state.settled = None; state.error = None;
        Ok(ticket)
    }

    pub(super) fn enqueue_scale(edit: ScopedImageScale) -> Result<(), String> {
        let mut state = STATE.try_lock().map_err(|_| "Dock settings transaction busy")?;
        let snap = backend::snapshot();
        state.refresh_unconfirmed(&snap);
        if state.blocked(&snap) || !same_managed_mode(&edit.source, &snap) {
            return Err("External output changed or a mode preview is active".into());
        }
        state.scale_edits.retain(|prior| prior.source.connector != edit.source.connector);
        state.scale_edits.push(edit);
        Ok(())
    }

    pub(super) fn confirm(ticket: u64) -> Result<(), String> {
        let mut state = STATE.try_lock().map_err(|_| "Dock settings transaction busy")?;
        let txn = state.active.as_mut().filter(|txn| txn.ticket == ticket).ok_or("Preview ticket is not current")?;
        if !txn.may_confirm(&backend::snapshot(), Instant::now()) { return Err("Preview is stale, unverified or expired".into()); }
        backend::confirm(ticket)?;
        txn.confirm_requested = true;
        // The independent guardian, not this worker's lifetime, owns timeout
        // and restoration. The worker handles durable save and final receipt.
        if let Err(err) = std::thread::Builder::new().name("dock-mode-save".into()).spawn(move || finish_confirmation(ticket)) {
            txn.cancelled = true; txn.confirm_requested = false; let _ = backend::cancel(ticket);
            return Err(format!("Mode preference worker unavailable: {err}"));
        }
        Ok(())
    }

    pub(super) fn cancel(ticket: u64) -> Result<(), String> {
        let mut state = STATE.try_lock().map_err(|_| "Dock settings transaction busy")?;
        let txn = state.active.as_mut().filter(|txn| txn.ticket == ticket).ok_or("Preview ticket is not current")?;
        txn.cancelled = true;
        backend::cancel(ticket)
    }

    fn failure(state: &mut Adapter, txn: &ModeTransaction, detail: String, staged: Option<&(PathBuf, PendingModeSave)>) {
        let detail = staged.map_or(detail.clone(), |(path, journal)| {
            match settle_disk(path, journal, false) {
                Ok(()) => format!("{detail}; previous confirmed preference restored"),
                Err(err) => format!("{detail}; saved preference recovery pending: {err}"),
            }
        });
        // C09 validates the same ticket and connection before restoration;
        // no connector name or fallback command can target a replacement head.
        let _ = backend::cancel(txn.ticket);
        state.error = Some((txn.generation, txn.ticket, detail));
        state.active = None; state.recovery_ready = false;
    }

    fn finish_confirmation(ticket: u64) {
        let mut staged: Option<(PathBuf, PendingModeSave)> = None;
        let mut cancellation_issued = false;
        loop {
            let snap = backend::snapshot();
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(txn) = state.active.as_ref().filter(|t| t.ticket == ticket).cloned() else { return; };
            // The guardian is the race arbiter: a real finalized receipt wins
            // over local deadline/cancel observed after it completed.
            if let Some((path, journal)) = staged.as_ref().filter(|(_, journal)| mode_save_finalized(journal, &snap)) {
                let owned = journal.candidate.owner.as_ref().is_some_and(|owner| backend::profile_owner(&snap).as_ref() == Some(owner));
                if !owned { failure(&mut state, &txn, "External profile owner changed".into(), staged.as_ref()); return; }
                let cleanup = settle_disk(path, journal, true);
                // Candidate is already durable/read-back. Cleanup only removes
                // the recovery journal; failure can be revalidated on restart.
                state.settled = Some((ticket, journal.candidate.clone()));
                state.error = cleanup.err().map(|e| (txn.generation, ticket, format!("Mode saved; journal cleanup pending: {e}")));
                state.active = None; state.recovery_ready = state.error.is_none();
                return;
            }
            let terminal = txn.same_scope(&snap) && matches!(snap.phase, ModePhase::Reverted | ModePhase::Failed);
            let now = Instant::now();
            let scope_lost = snap.generation != 0 && snap.generation != txn.generation;
            if terminal || scope_lost {
                failure(&mut state, &txn, "Mode preference was not finalized".into(), staged.as_ref()); return;
            }
            if txn.cancelled || now >= txn.deadline || snap.phase == ModePhase::Unavailable {
                if staged.is_none() {
                    failure(&mut state, &txn, "Mode preference was not finalized".into(), None); return;
                }
                // FINALIZE was accepted; only the guardian can decide its
                // race with CANCEL/expiry. Keep the durable journal until a
                // real final/reverted/new-generation receipt resolves it.
                if !cancellation_issued { let _ = backend::cancel(txn.ticket); cancellation_issued = true; }
                if snap.phase == ModePhase::Unavailable || now >= txn.deadline + Duration::from_secs(2) {
                    state.error = Some((txn.generation, ticket, "Finalization receipt unavailable; saved journal recovery pending".into()));
                    state.active = None; state.recovery_ready = false; return;
                }
                drop(state); std::thread::sleep(Duration::from_millis(40)); continue;
            }
            if staged.is_none() && txn.same_scope(&snap) && snap.phase == ModePhase::Confirmed
                && txn.confirmed_record(&snap, Instant::now()).is_none() {
                failure(&mut state, &txn, "Confirmed preview does not match the pending exact request".into(), None); return;
            }
            if staged.is_none() && let Some(record) = txn.confirmed_record(&snap, Instant::now()) {
                let result = (|| -> Result<(PathBuf, PendingModeSave), String> {
                    let path = DockStateMachine::default_store_path().ok_or("Dock profile path unavailable")?;
                    let mut next = DockStateMachine::read_confirmable_store(&path).map_err(|e| e.to_string())?;
                    if record.owner.as_ref().is_none_or(|owner| backend::profile_owner(&snap).as_ref() != Some(owner)) { return Err("External profile owner changed".into()); }
                    next.stage_mode_save(ticket, record)?;
                    let journal = next.pending_mode_save.clone().ok_or("Missing staged mode journal")?;
                    if let Err(err) = next.save_to_path(&path) {
                        // Atomic replacement may have succeeded before its
                        // readback failed. Restore only our exact candidate.
                        let restore = settle_disk(&path, &journal, false);
                        return Err(format!("Mode preference persistence failed: {err}; recovery: {restore:?}"));
                    }
                    Ok((path, journal))
                })();
                match result {
                    Ok(saved) => {
                        staged = Some(saved);
                        let current = backend::snapshot();
                        if txn.confirmed_record(&current, Instant::now()).as_ref() != staged.as_ref().map(|(_, j)| &j.candidate) {
                            failure(&mut state, &txn, "External mode changed during preference save".into(), staged.as_ref()); return;
                        }
                        if let Err(err) = backend::finalize(ticket) {
                            failure(&mut state, &txn, format!("Mode finalization rejected: {err}"), staged.as_ref()); return;
                        }
                    }
                    Err(err) => { failure(&mut state, &txn, err, None); return; }
                }
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

pub(crate) fn mode_snapshot() -> ModeSnapshot {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_mode_adapter::snapshot() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { unavailable_mode_snapshot("Managed external output modes are unavailable on this platform") }
}
pub(crate) fn begin_preview(reviewed: &ModeSnapshot, target: Option<OutputMode>) -> Result<u64, String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_mode_adapter::begin(reviewed, target) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (reviewed, target); Err("Managed external output modes are unavailable".into()) }
}
pub(crate) fn confirm_preview(ticket: u64) -> Result<(), String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_mode_adapter::confirm(ticket) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = ticket; Err("Managed external output modes are unavailable".into()) }
}
pub(crate) fn cancel_preview(ticket: u64) -> Result<(), String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_mode_adapter::cancel(ticket) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = ticket; Err("Managed external output modes are unavailable".into()) }
}

/// Returns `true` only for safe external DP / HDMI DRM connector names (never `DSI-1` or `eDP-*`).
pub(crate) fn is_external_connector_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    let valid_prefix = name.starts_with("DP-") || name.starts_with("HDMI-");
    valid_prefix
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Extract an external DP/HDMI connector name from a `/sys/class/drm/card*-*` entry name.
/// Returns `None` for internal panels (`DSI-1`, `eDP-1`) or non-connector entries.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_drm_connector_name(dir_name: &str) -> Option<String> {
    let rest = dir_name.strip_prefix("card")?;
    let (card_digits, connector) = rest.split_once('-')?;
    if card_digits.is_empty() || !card_digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    is_external_connector_name(connector).then(|| connector.to_owned())
}

/// Parse read-only `/sys/class/drm/card*-*/status` content.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_drm_status(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case("connected")
}

/// Parse read-only `swaymsg -t get_outputs -r` JSON for external DP/HDMI outputs.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_sway_get_outputs_external(raw_json: &str) -> Vec<ExternalDisplayProbe> {
    let Ok(serde_json::Value::Array(outputs)) = serde_json::from_str::<serde_json::Value>(raw_json)
    else {
        return Vec::new();
    };
    let mut probes = Vec::new();
    for out in &outputs {
        let Some(name) = out.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if !is_external_connector_name(name)
            || super::panel_refresh::unique_active_sway_output(&outputs, name).is_none()
        {
            continue;
        }
        // DRM can establish physical connection independently, but never
        // revalidate an inactive head's cached timing or HDR status.
        let mode = mode_from_json(&out["current_mode"]).map(|(mode, _)| mode);
        let hdr_active = out
            .get("hdr")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        probes.push(ExternalDisplayProbe {
            connector_id: name.to_owned(),
            connected: true,
            mode,
            hdr_active,
        });
    }
    probes
}

/// Build a safe, DPMS-free `swaymsg` argv vector for an external docked display mode.
///
/// Strictly refuses any command targeting `DSI-1` or toggling DPMS (`ALLOW_USERLAND_DPMS_TOGGLE == false`).
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn build_sway_output_mode_cmd(plan: &ActiveOutputPlan) -> Option<Vec<String>> {
    if ALLOW_USERLAND_DPMS_TOGGLE {
        return None;
    }
    let DockMode::Docked { connector_id } = &plan.mode_state else {
        return None;
    };
    if connector_id != &plan.connector_id || !is_external_connector_name(connector_id) || !plan.display_mode.is_valid() {
        return None;
    }
    let mode_arg = format!(
        "{}x{}@{}Hz",
        plan.display_mode.width, plan.display_mode.height, plan.display_mode.refresh_hz
    );
    Some(vec![
        "--".into(),
        "output".into(),
        connector_id.clone(),
        "mode".into(),
        mode_arg,
    ])
}

/// Build a safe `wpctl set-default <id>` argv vector when `audio_sink` is a numeric PipeWire node ID.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn build_wpctl_set_default_cmd(audio_sink: &str) -> Option<Vec<String>> {
    let trimmed = audio_sink.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(vec!["set-default".into(), trimmed.to_owned()])
}

#[cfg(any(test, target_os = "linux"))]
fn is_hdmi_sink_name(lower_name: &str) -> bool {
    lower_name.contains("hdmi")
}

#[cfg(any(test, target_os = "linux"))]
fn is_dp_sink_name(lower_name: &str) -> bool {
    lower_name.contains("displayport")
        || lower_name.contains("display port")
        || lower_name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "dp")
}

/// Select only a live audio sink (never a source or stream). Numeric preferences
/// keep their existing meaning while present. The symbolic per-mode defaults
/// are resolved at hotplug time because PipeWire can reassign IDs after resume.
#[cfg(any(test, target_os = "linux"))]
fn resolve_audio_sink<'a>(plan: &ActiveOutputPlan, snapshot: &'a super::audio_mixer::WpctlStatusSnapshot) -> Option<&'a str> {
    let nodes: Vec<_> = snapshot.sinks.iter()
        .filter(|n| n.id.parse::<std::num::NonZeroU32>().is_ok() && n.id.bytes().all(|c| c.is_ascii_digit()))
        .collect();
    let preferred = plan.audio_sink.trim();
    if let Some(n) = nodes.iter().find(|n| n.id == preferred || n.friendly_name.eq_ignore_ascii_case(preferred)) {
        return Some(n.id.as_str());
    }
    let stale_numeric = preferred.parse::<std::num::NonZeroU32>().is_ok()
        && preferred.bytes().all(|c| c.is_ascii_digit());
    let docked = matches!(&plan.mode_state, DockMode::Docked { .. });
    let candidates: Vec<_> = nodes.into_iter().filter(|n| {
        let name = n.friendly_name.to_lowercase();
        let external = is_hdmi_sink_name(&name) || is_dp_sink_name(&name);
        if docked {
            external
        } else {
            !external && !["bluez", "bluetooth", "usb", "wireless"].iter().any(|s| name.contains(*s)) &&
                ["speaker", "headphone", "headset", "analog stereo", "built-in audio", "扬声器", "耳机"].iter().any(|s| name.contains(*s))
        }
    }).collect();
    if docked {
        let connector = plan.connector_id.to_ascii_lowercase();
        let mut exact = candidates.iter().filter(|n|
            n.friendly_name.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(|word| word == connector));
        if let (Some(node), None) = (exact.next(), exact.next()) { return Some(node.id.as_str()); }
        if stale_numeric && candidates.len() > 1 {
            let wants_hdmi = connector.starts_with("hdmi");
            let wants_dp = connector.starts_with("dp");
            let mut family_matches: Vec<_> = candidates.iter().copied().filter(|n| {
                let name = n.friendly_name.to_lowercase();
                let hdmi = is_hdmi_sink_name(&name);
                let dp = is_dp_sink_name(&name);
                (wants_hdmi && hdmi && !dp) || (wants_dp && dp && !hdmi)
            }).collect();
            if family_matches.is_empty() {
                family_matches = candidates.iter().copied().filter(|n| {
                    let name = n.friendly_name.to_lowercase();
                    (wants_hdmi && is_hdmi_sink_name(&name)) || (wants_dp && is_dp_sink_name(&name))
                }).collect();
            }
            let pool = if family_matches.is_empty() { &candidates } else { &family_matches };
            return pool.iter().copied().find(|n| n.is_default)
                .or_else(|| pool.iter().copied().min_by_key(|n| n.id.parse::<u32>().unwrap_or(u32::MAX)))
                .map(|n| n.id.as_str());
        }
    }
    // Do not arbitrarily route to the first of several different displays.
    let default = candidates.iter().find(|n| n.is_default);
    default.map(|n| n.id.as_str()).or_else(|| match candidates.as_slice() {
        [only] => Some(only.id.as_str()),
        _ if stale_numeric => candidates.iter().copied()
            .min_by_key(|n| n.id.parse::<u32>().unwrap_or(u32::MAX))
            .map(|n| n.id.as_str()),
        _ => None,
    })
}

/// Sway only has a uniform output scale. Fit and Fill choose the limiting
/// axis of Aurora's 1920x1080 canvas; never confuse wallpaper "stretch" with
/// non-uniform application scaling.
#[cfg(any(test,target_os="linux"))]
fn output_scale(plan: &ActiveOutputPlan) -> Result<(f64, &'static str), String> {
    let x = f64::from(plan.display_mode.width) / f64::from(HANDHELD_DEFAULT_WIDTH);
    let y = f64::from(plan.display_mode.height) / f64::from(HANDHELD_DEFAULT_HEIGHT);
    let (scale, filter) = match plan.scaling {
        ScalingMode::Auto => (x.min(y).round().max(1.0), "smart"),
        ScalingMode::Native => (1.0, "nearest"),
        ScalingMode::Integer => (x.min(y).floor().max(1.0), "nearest"),
        ScalingMode::Fit => (x.min(y), "linear"),
        ScalingMode::Fill => (x.max(y), "linear"),
        ScalingMode::Stretch if (x - y).abs() < f64::EPSILON => (x, "linear"),
        ScalingMode::Stretch => return Err("Sway does not support non-uniform application stretching".into()),
    };
    Ok((scale, filter))
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn planned_scale_factor(plan: &ActiveOutputPlan) -> Option<f64> {
    output_scale(plan).ok().map(|(scale, _)| scale)
}

/// Real external display scale drift readback, strictly separate from an
/// applied `DockReceipt::requested` receipt. Never implies the saved
/// preference is currently active and never triggers automatic rewrites.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ObservedScaleDrift {
    pub saved_plan: ActiveOutputPlan,
    pub observed_scale: f64,
    pub observed_filter: super::display_ergonomics::live_output::ImageFilter,
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn exact_representable_scale_256(scale: f64) -> Option<i32> {
    if !scale.is_finite() { return None; }
    let fixed = scale * 256.0;
    ((1.0..=65536.0).contains(&fixed) && fixed.fract() == 0.0).then_some(fixed as i32)
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn image_filter_name(
    filter: super::display_ergonomics::live_output::ImageFilter,
) -> &'static str {
    use super::display_ergonomics::live_output::ImageFilter;
    match filter {
        ImageFilter::Smart => "smart",
        ImageFilter::Nearest => "nearest",
        ImageFilter::Linear => "linear",
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_known_image_filter(
    raw: Option<&str>,
) -> Option<super::display_ergonomics::live_output::ImageFilter> {
    use super::display_ergonomics::live_output::ImageFilter;
    match raw? {
        "smart" => Some(ImageFilter::Smart),
        "nearest" => Some(ImageFilter::Nearest),
        "linear" => Some(ImageFilter::Linear),
        _ => None,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn policy_matches_observed(
    plan: &ActiveOutputPlan,
    observed_scale: f64,
    observed_filter: Option<&str>,
) -> bool {
    output_scale(plan).is_ok_and(|(wanted, needed)| {
        (observed_scale - wanted).abs() <= 1.0 / 120.0
            && observed_filter.is_none_or(|seen| {
                seen == needed || (needed == "smart" && seen == "nearest")
            })
    })
}

/// Classify a verified external scale drift from the live Sway readback and
/// guardian snapshot. Unknown filters, unrepresentable scales, unpowered or
/// unstable-identity heads, and already-matching scales return `None`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn classify_observed_scale_drift(
    plan: &ActiveOutputPlan,
    snap: &ModeSnapshot,
    outputs: &serde_json::Value,
) -> Option<ObservedScaleDrift> {
    if plan.managed_image_connector() != Some(snap.connector.as_str())
        || !same_managed_mode(snap, snap)
    {
        return None;
    }
    let output = exact_active_sway_output(outputs, snap)?;
    if output["power"].as_bool() != Some(true) {
        return None;
    }
    let observed_scale = output["scale"].as_f64()?;
    exact_representable_scale_256(observed_scale)?;
    let observed_filter = parse_known_image_filter(output["scale_filter"].as_str())?;
    if policy_matches_observed(plan, observed_scale, Some(image_filter_name(observed_filter))) {
        return None;
    }
    let parsed = super::display_ergonomics::live_output::parse(outputs);
    let mut matching = parsed.iter().filter(|row| row.id.0 == snap.connector);
    let live = matching.next()?;
    if matching.next().is_some() || !live.id.stable_external() {
        return None;
    }
    Some(ObservedScaleDrift {
        saved_plan: plan.clone(),
        observed_scale,
        observed_filter,
    })
}

/// Supported same-filter scaling choices reachable from a verified drifted
/// observation without changing the native filter or violating 24.8 encoding.
/// May include `drift.saved_plan.scaling` itself for explicit restoration.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn managed_drift_scale_choices(drift: &ObservedScaleDrift) -> Vec<ScalingMode> {
    if exact_representable_scale_256(drift.observed_scale).is_none() {
        return Vec::new();
    }
    let observed_filter = image_filter_name(drift.observed_filter);
    ScalingMode::ALL
        .into_iter()
        .filter(|&scaling| {
            let candidate = ActiveOutputPlan {
                scaling,
                ..drift.saved_plan.clone()
            };
            let Ok((wanted, needed)) = output_scale(&candidate) else {
                return false;
            };
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            {
                scale_factors(drift.observed_scale, wanted, Some(observed_filter), needed).is_ok()
            }
            #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
            {
                let _ = (wanted, needed, observed_filter);
                false
            }
        })
        .collect()
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn managed_scale_choices(plan: &ActiveOutputPlan) -> Vec<ScalingMode> {
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let witness={
        let r=dock_receipt();
        (r.requested.as_ref()==Some(plan)).then_some(r.native_policy).flatten()
    };
    ScalingMode::ALL.into_iter().filter(|&scaling| {
        let Ok((_factor,_filter))=output_scale(&ActiveOutputPlan { scaling, ..plan.clone() }) else {return false;};
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        if let Some((prior,observed))=&witness {
            return scaling==plan.scaling || scale_factors(*prior,_factor,Some(observed.as_str()),_filter).is_ok();
        }
        true
    }).collect()
}

#[cfg(any(test,target_os="linux"))]
fn mode_from_json(value: &serde_json::Value) -> Option<(DisplayMode, u32)> {
    let width = u32::try_from(value["width"].as_u64()?).ok()?;
    let height = u32::try_from(value["height"].as_u64()?).ok()?;
    let mhz = u32::try_from(value["refresh"].as_u64()?).ok()?;
    let mode = DisplayMode::new(width,height,mhz.checked_add(500)? / 1000);
    mode.is_valid().then_some((mode,mhz))
}

#[cfg(any(test,target_os="linux"))]
fn named_output<'a>(outputs: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    outputs.as_array()?.iter().find(|o| o["name"].as_str() == Some(name))
}

#[cfg(any(test,target_os="linux"))]
fn verify_mode_args(plan: &ActiveOutputPlan, output: &serde_json::Value)
    -> Result<(Vec<String>,u32,f64),String> {
    let mut args = build_sway_output_mode_cmd(plan).ok_or("invalid external connector or mode")?;
    if output["name"].as_str() != Some(plan.connector_id.as_str()) { return Err("display identity changed".into()); }
    let (scale,filter) = output_scale(plan)?;
    let advertised = output["modes"].as_array().into_iter().flatten()
        .filter_map(mode_from_json).filter(|(m,_)| m == &plan.display_mode);
    let current = mode_from_json(&output["current_mode"]).filter(|(m,_)| m == &plan.display_mode);
    let (_,mhz) = current.or_else(|| advertised.min_by_key(|(_,rate)| rate.abs_diff(plan.display_mode.refresh_hz*1000)))
        .ok_or("requested mode is not advertised on this connector")?;
    // Use the exact advertised millihertz (e.g. 59.940 rather than guessing 60).
    *args.last_mut().unwrap() = format!("{}x{}@{}.{:03}Hz",plan.display_mode.width,plan.display_mode.height,mhz/1000,mhz%1000);
    args.insert(3,"enable".into()); // selector already validated as external only
    args.extend(["scale".into(),format!("{scale:.6}"),"scale_filter".into(),filter.into()]);
    Ok((args,mhz,scale))
}

#[cfg(any(test,target_os="linux"))]
fn ipc_ack(raw: &serde_json::Value) -> Result<(),String> {
    let replies = raw.as_array().filter(|a| !a.is_empty()).ok_or("missing Sway command receipt")?;
    for r in replies {
        if r["success"].as_bool() != Some(true) {
            let detail = r["error"].as_str().unwrap_or("Sway rejected output command");
            return Err(detail.chars().filter(|c| !c.is_control()).take(240).collect());
        }
    }
    Ok(())
}

#[cfg(target_os="linux")]
fn command_output<S: AsRef<std::ffi::OsStr>>(tool: &str, args: &[S]) -> Result<String,String> {
    let mut cmd = tokio::process::Command::new(tool);
    cmd.args(args);
    run_command_output(tool, cmd)
}

#[cfg(target_os="linux")]
fn run_command_output(tool: &str, mut cmd: tokio::process::Command) -> Result<String,String> {
    // Called only on our blocking workers. Cancellation kills the subprocess,
    // not just its waiter, so a wedged compositor cannot hold the controller.
    let rt = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
    cmd.env("LC_ALL","C").kill_on_drop(true);
    let out = rt.block_on(async { tokio::time::timeout(std::time::Duration::from_secs(3),cmd.output()).await })
        .map_err(|_| format!("{tool} timed out"))?.map_err(|e| format!("{tool}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{tool}: {} {}",out.status,String::from_utf8_lossy(&out.stderr)
            .chars().filter(|c| !c.is_control()).take(180).collect::<String>()));
    }
    if out.stdout.len() > 2*1024*1024 { return Err(format!("{tool}: output too large")); }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

#[cfg(target_os="linux")]
pub(crate) fn sway_outputs() -> Result<serde_json::Value,String> {
    if !live_dock_session() { return Err("Managed display session unavailable".into()); }
    // The Odin bundle need not be on PATH. Resolve only this fixed read
    // command and inherit the managed session's SWAYSOCK without discovery.
    let bin = super::panel_refresh::resolve_swaymsg_bin();
    let read = super::panel_refresh::build_sway_get_outputs_command(&bin, None);
    let v: serde_json::Value = serde_json::from_str(&run_command_output("swaymsg", read.into())?)
        .map_err(|e| e.to_string())?;
    if !v.is_array() { return Err("invalid Sway output list".into()); }
    Ok(v)
}

#[cfg(target_os="linux")]
fn sway_cmd(args: &[String]) -> Result<(),String> {
    let mut cli = vec!["-r".into()];
    cli.extend_from_slice(args);
    let v = serde_json::from_str(&command_output("swaymsg",&cli)?).map_err(|e| e.to_string())?;
    ipc_ack(&v)
}

#[cfg(target_os="linux")]
fn probe_with_outputs(outputs: Option<&serde_json::Value>) -> Vec<ExternalDisplayProbe> {
    let mut probes = BTreeMap::new();
    if let Some(outputs) = outputs {
        for p in parse_sway_get_outputs_external(&outputs.to_string()) {
            probes.insert(p.connector_id.clone(),p);
        }
    }
    let mut statuses = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().and_then(parse_drm_connector_name) else { continue; };
            let Ok(raw) = std::fs::read_to_string(entry.path().join("status")) else { continue; };
            if !matches!(raw.trim(),"connected"|"disconnected") { continue; }
            // Multiple DRM cards can expose the same connector name.
            *statuses.entry(name).or_insert(false) |= parse_drm_status(&raw);
        }
    }
    for (name,connected) in statuses {
        let p = probes.entry(name.clone()).or_insert(ExternalDisplayProbe {
            connector_id: name, connected, mode: None, hdr_active: false,
        });
        p.connected = connected; // explicit physical disconnect beats stale Sway state
    }
    probes.into_values().collect()
}

#[cfg(target_os="linux")]
fn apply_external(plan: &ActiveOutputPlan, before: &serde_json::Value) -> Result<(),String> {
    let out = named_output(before,&plan.connector_id).ok_or("external connector not in Sway")?;
    let (args,mhz,scale) = verify_mode_args(plan,out)?;
    sway_cmd(&args)?;
    let observed = sway_outputs()?;
    let o = named_output(&observed,&plan.connector_id).ok_or("external connector detached during apply")?;
    if o["active"].as_bool()!=Some(true) || mode_from_json(&o["current_mode"])!=Some((plan.display_mode,mhz))
        || !o["scale"].as_f64().is_some_and(|actual| (actual-scale).abs()<=1.0/120.0) {
        return Err("Sway mode/refresh/scale readback does not match the request".into());
    }
    Ok(())
}

#[cfg(target_os="linux")]
fn focus_handheld() -> Result<(),String> {
    // Never disable, reconfigure or power-cycle the panel. The private Sway
    // session keeps DSI-1 alive while docked and handles workspace migration.
    let transfer_error = sway_outputs().ok().and_then(|v| {
        let active = v.as_array()?.iter().find(|o| o["focused"].as_bool()==Some(true))?;
        if !active["name"].as_str().is_some_and(is_external_connector_name) { return None; }
        // Preserve the foreground workspace if the cable is still connected
        // but applying its profile failed. Never move unrelated workspaces.
        sway_cmd(&["--","move","workspace","to","output",HANDHELD_CONNECTOR].map(String::from)).err()
    });
    // Always attempt focus, even when the preceding read or move failed.
    sway_cmd(&["--".into(),"focus".into(),"output".into(),HANDHELD_CONNECTOR.into()])?;
    let observed = sway_outputs()?;
    let panel = named_output(&observed,HANDHELD_CONNECTOR).ok_or("DSI-1 unavailable")?;
    if panel["active"].as_bool()!=Some(true) || panel["focused"].as_bool()!=Some(true) { return Err("DSI-1 focus not confirmed".into()); }
    if let Some(e)=transfer_error { return Err(format!("DSI-1 focused; workspace could not be restored: {e}")); }
    Ok(())
}

#[cfg(target_os="linux")]
fn route_audio(plan: &ActiveOutputPlan) {
    if let Ok(raw) = command_output("wpctl",&["status"]) {
        let snap = super::audio_mixer::parse_wpctl_status(&raw);
        if let Some(args) = resolve_audio_sink(plan,&snap).and_then(build_wpctl_set_default_cmd) {
            if let Err(err) = command_output("wpctl",&args) { tracing::warn!("dock audio: {err}"); }
        }
    }
}

#[cfg(any(target_os="linux",test))]
fn apply_route(plan: &ActiveOutputPlan, external: impl FnOnce() -> Result<(),String>,
               fallback: impl FnOnce() -> Result<(),String>) -> (bool,String) {
    if matches!(plan.mode_state,DockMode::Docked { .. }) {
        match external() {
            Ok(()) => return (true,format!("{}: {}x{}@{}Hz, {:?}",plan.connector_id,
                plan.display_mode.width,plan.display_mode.height,plan.display_mode.refresh_hz,plan.scaling)),
            Err(err) => return (false,match fallback() {
                Ok(()) => format!("{err}; fallback: DSI-1 confirmed"),
                Err(f) => format!("{err}; DSI-1 fallback failed: {f}"),
            }),
        }
    }
    match fallback() {
        Ok(()) => (true,"DSI-1 confirmed".into()),
        Err(e) => (false,format!("DSI-1 fallback failed: {e}")),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn same_dock_scope(old: &ModeSnapshot, current: &ModeSnapshot) -> bool {
    old.generation == current.generation
        && old.connector == current.connector
        && old.current == current.current
        && old.modes == current.modes
        && old.automatic == current.automatic
        && old.ticket == current.ticket
        && old.phase == current.phase
        && (old.remaining_ms > 0) == (current.remaining_ms > 0)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct DockOutputIdentity {
    generation: u64,
    identity: Option<super::display_ergonomics::live_output::Identity>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl DockOutputIdentity {
    const fn new() -> Self {
        Self { generation: 0, identity: None }
    }

    fn retired(&self, generation: u64) -> bool {
        generation != 0 && (generation < self.generation
            || (generation == self.generation && self.identity.is_none()))
    }

    fn observe_departure(&mut self, source: &ModeSnapshot, outputs: Option<&serde_json::Value>) {
        let (generation, connector) = if source.generation == 0 {
            let Some(identity) = self.identity.as_ref() else { return; };
            (self.generation, identity.0.as_str())
        } else if source.generation >= self.generation && is_external_connector_name(&source.connector) {
            (source.generation, source.connector.as_str())
        } else {
            return;
        };
        // Do not mistake transport loss, a malformed/ambiguous reply or
        // DPMS without a disconnected head for positive departure evidence.
        let Some(rows) = outputs.and_then(|value| value.as_array()).filter(|rows| !rows.is_empty()) else { return; };
        if rows.iter().any(|row| row["name"].as_str().is_none_or(str::is_empty)) { return; }
        let mut matching = rows.iter().filter(|row| row["name"].as_str() == Some(connector));
        let departed = match matching.next() {
            None => true,
            Some(row) if matching.next().is_none() => {
                row["active"].as_bool() == Some(false)
                    // The independent Sway read can prove a physical replacement
                    // before its different exact mode/roster agrees with the
                    // guardian. The normal receipt path then cannot call retain
                    // with the replacement identity. Do not let a later cached
                    // read of the old head resurrect that generation.
                    || (generation == self.generation
                        && self.identity.as_ref().is_some_and(|prior| prior.0 == connector
                            && exact_sway_mode(&row["current_mode"]).is_some_and(|mode|
                                row["modes"].as_array().is_some_and(|modes|
                                    modes.iter().any(|value| exact_sway_mode(value) == Some(mode))))
                            && outputs.is_some_and(|raw|
                                super::display_ergonomics::live_output::parse(raw).iter().any(|output|
                                    output.id.0 == connector && output.power == Some(true)
                                        && output.id.stable_external()
                                        && output.id.1[2].trim() != prior.1[2].trim()))))
            }
            Some(_) => false,
        };
        if departed {
            // Keep the generation as a tombstone. A late exact same-serial
            // read cannot revive this review; a new guardian generation can.
            self.generation = generation;
            self.identity = None;
        }
    }

    fn retain(&mut self, receipt: &mut DockReceipt) {
        let Some(source) = receipt.source.as_ref().filter(|source| source.generation != 0) else {
            receipt.output_identity = None;
            return;
        };
        let Some(identity) = receipt.output_identity.as_ref() else { return; };
        if self.retired(source.generation) {
            receipt.output_identity = None;
        } else if source.generation == self.generation {
            if self.identity.as_ref() != Some(identity) {
                // The guardian is between observations. Do not rebind this
                // generation to the replacement, or resurrect the first panel
                // on another asynchronous read. A new generation must prove it.
                self.identity = None;
                receipt.output_identity = None;
            }
        } else {
            self.generation = source.generation;
            self.identity = Some(identity.clone());
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Default)]
pub(crate) struct DockReceipt {
    pub requested: Option<ActiveOutputPlan>,
    pub modes: Vec<DisplayMode>,
    pub detail: String,
    #[cfg(any(test, target_arch = "aarch64"))]
    source: Option<ModeSnapshot>,
    // Full powered output identity from the worker's independent exact
    // Sway read. A connector label and unchanged timing do not prove that a
    // subsequent Settings sample is still from this physical output.
    #[cfg(any(test, target_arch = "aarch64"))]
    output_identity: Option<super::display_ergonomics::live_output::Identity>,
    #[cfg(any(test, target_arch = "aarch64"))]
    owned_scale: Option<(ModeSnapshot,ModeSnapshot)>,
    #[cfg(any(test,target_arch="aarch64"))]
    native_policy: Option<(f64,String)>,
    #[cfg(any(test, target_arch = "aarch64"))]
    observed_drift: Option<ObservedScaleDrift>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl DockReceipt {
    pub(crate) fn for_source(source: &ModeSnapshot) -> Self {
        Self {
            source: Some(source.clone()),
            ..Self::default()
        }
    }

    pub(crate) fn with_observed_output(mut self, outputs: &serde_json::Value) -> Self {
        use super::display_ergonomics::live_output::parse;
        self.output_identity = self.source.as_ref().and_then(|source| {
            exact_active_sway_output(outputs, source)?;
            parse(outputs).into_iter().find(|output| {
                output.id.0 == source.connector
                    && output.id.stable_external()
                    && output.power == Some(true)
            }).map(|output| output.id)
        });
        self
    }

    fn for_current(self, current: &ModeSnapshot) -> Self {
        if self.source.as_ref().is_some_and(|old| !same_dock_scope(old, current)) {
            // The legacy plan is rounded to Hz and cannot vouch for this
            // connector, generation or exact mode, even if its label matches.
            return Self {
                detail: "Current external display status is not verified".into(),
                ..Self::default()
            };
        }
        self
    }
}

#[cfg(any(test, target_os = "linux"))]
impl DockReceipt {
    /// A rounded profile is presentation only. The independent Sway
    /// observation and the receipt must agree on the full mode, not just Hz.
    /// An unknown power state is not an editable external output.
    pub(crate) fn image_output_generation(
        &self, output: &super::display_ergonomics::live_output::Output,
    ) -> Option<u64> {
        #[cfg(any(test, target_arch = "aarch64"))]
        {
            let source = self.source.as_ref()?;
            let mode = source.current?;
            (same_managed_mode(source, source)
                && is_external_connector_name(&source.connector)
                && output.id.0 == source.connector
                && self.output_identity.as_ref() == Some(&output.id)
                && output.power == Some(true)
                && output.mode == Some((mode.width, mode.height, mode.mhz)))
                .then_some(source.generation)
        }
        #[cfg(not(any(test, target_arch = "aarch64")))]
        {
            let _ = output;
            None
        }
    }

    /// Both witnesses must come from the same managed connector generation,
    /// exact mode and review turn. A new connection with the same name/EDID
    /// is not the original image edit target.
    pub(crate) fn same_image_scope(&self, current: &Self) -> bool {
        #[cfg(any(test, target_arch = "aarch64"))]
        {
            self.output_identity.as_ref().is_some_and(|id|
                current.output_identity.as_ref() == Some(id))
                && self.source.as_ref().zip(current.source.as_ref())
                .is_some_and(|(old, new)| old.generation != 0
                    && is_external_connector_name(&old.connector)
                    && (same_dock_scope(old, new) || current.owned_scale.as_ref().is_some_and(|(from,to)|
                        same_dock_scope(old,from) && same_dock_scope(new,to))))
        }
        #[cfg(not(any(test, target_arch = "aarch64")))]
        {
            let _ = current;
            false
        }
    }

    /// Separate verified scale-drift readback. Strictly `None` whenever an
    /// applied receipt (`requested`) exists or the scope is unverified.
    pub(crate) fn observed_scale_drift(&self) -> Option<&ObservedScaleDrift> {
        #[cfg(any(test, target_arch = "aarch64"))]
        {
            (self.requested.is_none() && self.source.is_some())
                .then_some(self.observed_drift.as_ref())
                .flatten()
        }
        #[cfg(not(any(test, target_arch = "aarch64")))]
        {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn with_observed_drift(mut self, drift: ObservedScaleDrift) -> Self {
        self.requested = None;
        self.observed_drift = Some(drift);
        self
    }
}

#[cfg(target_os = "linux")]
static RECEIPT: std::sync::Mutex<Option<DockReceipt>> = std::sync::Mutex::new(None);

#[cfg(target_os = "linux")]
pub(crate) fn dock_receipt() -> DockReceipt {
    let receipt = RECEIPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default();
    #[cfg(target_arch = "aarch64")]
    if receipt.source.is_some() {
        // Nonblocking guardian observation, not another Sway or device probe.
        return receipt.for_current(&crate::odin_sway::output_mode::snapshot());
    }
    receipt
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
enum DockEdit { Scale(String,ScalingMode), Mode(String,DisplayMode) }

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
static EDITS: std::sync::Mutex<Vec<DockEdit>> = std::sync::Mutex::new(Vec::new());

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq)]
enum ScopedScaleKind {
    /// Normal scale edit starting from a confirmed applied preference.
    Confirmed,
    /// Explicit manual recovery or same-filter switch from a verified drift.
    DriftRecovery { drift: ObservedScaleDrift },
    /// Explicit rollback back to the exact previously observed drifted scale.
    RollbackObserved {
        target_scale: f64,
        target_filter: super::display_ergonomics::live_output::ImageFilter,
        restore_plan: ActiveOutputPlan,
    },
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct ScopedImageScale {
    source: ModeSnapshot,
    owner: Option<String>,
    observed: super::display_ergonomics::live_output::Output,
    previous: ActiveOutputPlan,
    scale: ScalingMode,
    kind: ScopedScaleKind,
}

#[cfg(target_os = "linux")]
pub(crate) fn enqueue_image_scale(
    reviewed: &DockReceipt,
    observed: &super::display_ergonomics::live_output::Output,
    scale: ScalingMode,
) -> Result<(), String> {
    #[cfg(target_arch = "aarch64")]
    {
        // Never rebind a click or rollback to a new live guardian snapshot.
        // The worker compares this original scope under its adapter mutex.
        let source = reviewed.source.as_ref()
            .filter(|_| reviewed.image_output_generation(observed).is_some())
            .ok_or("External image scale was not confirmed")?;
        let previous=reviewed.requested.clone().ok_or("Missing reviewed dock profile")?;
        let desired=ActiveOutputPlan{scaling:scale,..previous.clone()};
        let (factor,wanted)=output_scale(&desired)?;
        let filter=observed.scale_filter.map(image_filter_name);
        scale_factors(observed.scale.ok_or("No native scale observation")?,factor,filter,wanted)?;
        managed_mode_adapter::enqueue_scale(ScopedImageScale {
            source: source.clone(),
            owner: Some(crate::odin_sway::output_mode::profile_owner(source).ok_or("External profile owner unavailable")?),
            observed: observed.clone(),
            previous,
            scale,
            kind: ScopedScaleKind::Confirmed,
        })
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = (reviewed, observed, scale);
        Err("Managed dock settings are unavailable on this platform".into())
    }
}

/// Queue an explicit manual scale recovery or supported same-filter selection
/// from a verified drifted external output. Strictly refuses applied receipts,
/// unknown filters, unrepresentable scales, or unauthenticated identities.
#[cfg(target_os = "linux")]
pub(crate) fn enqueue_drift_image_scale(
    reviewed: &DockReceipt,
    observed: &super::display_ergonomics::live_output::Output,
    scale: ScalingMode,
) -> Result<(), String> {
    #[cfg(target_arch = "aarch64")]
    {
        if reviewed.requested.is_some() {
            return Err("Reviewed scale drift is no longer active".into());
        }
        let drift = reviewed
            .observed_scale_drift()
            .cloned()
            .ok_or("External image scale drift was not confirmed")?;
        let source = reviewed
            .source
            .as_ref()
            .filter(|_| {
                reviewed.image_output_generation(observed).is_some()
                    && observed.id.stable_external()
                    && observed.image_scale_for(&drift.saved_plan).is_none()
            })
            .ok_or("External image scale drift was not confirmed")?;
        let prior = observed.scale.ok_or("No native scale observation")?;
        if exact_representable_scale_256(prior) != exact_representable_scale_256(drift.observed_scale)
            || observed.scale_filter != Some(drift.observed_filter)
        {
            return Err("Observed external image scale changed".into());
        }
        let desired = ActiveOutputPlan {
            scaling: scale,
            ..drift.saved_plan.clone()
        };
        let (factor, wanted) = output_scale(&desired)?;
        scale_factors(
            drift.observed_scale,
            factor,
            Some(image_filter_name(drift.observed_filter)),
            wanted,
        )?;
        managed_mode_adapter::enqueue_scale(ScopedImageScale {
            source: source.clone(),
            owner: Some(crate::odin_sway::output_mode::profile_owner(source).ok_or("External profile owner unavailable")?),
            observed: observed.clone(),
            previous: drift.saved_plan.clone(),
            scale,
            kind: ScopedScaleKind::DriftRecovery { drift },
        })
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = (reviewed, observed, scale);
        Err("Managed dock settings are unavailable on this platform".into())
    }
}

/// Queue an explicit rollback from a post-apply receipt back to the exact
/// previously observed drifted scale and saved profile without altering preferences.
#[cfg(target_os = "linux")]
pub(crate) fn enqueue_observed_scale_rollback(
    reviewed: &DockReceipt,
    applied: &super::display_ergonomics::live_output::Output,
    original: &super::display_ergonomics::live_output::Output,
    restore_plan: &ActiveOutputPlan,
) -> Result<(), String> {
    #[cfg(target_arch = "aarch64")]
    {
        let source = reviewed
            .source
            .as_ref()
            .filter(|_| {
                reviewed.image_output_generation(applied).is_some()
                    && applied.id == original.id
                    && applied.mode == original.mode
                    && applied.id.stable_external()
            })
            .ok_or("Rollback external display scope changed")?;
        let previous = reviewed.requested.clone().ok_or("Missing applied dock profile for rollback")?;
        let target_scale = original
            .scale
            .filter(|&s| exact_representable_scale_256(s).is_some())
            .ok_or("Original observed scale is not representable")?;
        let target_filter = original
            .scale_filter
            .ok_or("Original scale filter unavailable for rollback")?;
        let applied_scale = applied.scale.ok_or("Applied scale unavailable for rollback")?;
        let applied_filter = applied.scale_filter.map(image_filter_name);
        scale_factors(
            applied_scale,
            target_scale,
            applied_filter,
            image_filter_name(target_filter),
        )?;
        managed_mode_adapter::enqueue_scale(ScopedImageScale {
            source: source.clone(),
            owner: Some(crate::odin_sway::output_mode::profile_owner(source).ok_or("External profile owner unavailable")?),
            observed: applied.clone(),
            previous,
            scale: restore_plan.scaling,
            kind: ScopedScaleKind::RollbackObserved {
                target_scale,
                target_filter,
                restore_plan: restore_plan.clone(),
            },
        })
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = (reviewed, applied, original, restore_plan);
        Err("Managed dock settings are unavailable on this platform".into())
    }
}

#[cfg(target_os="linux")]
pub(crate) fn live_dock_session() -> bool {
    cfg!(target_arch = "aarch64") && std::env::var("AURORA_ODIN_SESSION").as_deref()==Ok("1")
        && std::env::var_os("SWAYSOCK").is_some_and(|s| !s.is_empty())
        && std::env::var("AURORA_SWAY_PID").ok().and_then(|s| s.parse::<u32>().ok()).is_some_and(|p|p>1)
        && ["AURORA_WAYLAND_PROBE","AURORA_MENU_PROBE","AURORA_ISOLATED_PROBE"].iter().all(|k|std::env::var_os(k).is_none())
}

// Managed native mode control and legacy image scale are fenced above; the
// old rounded-mode/enable route is never available on the managed target.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn exact_sway_mode(value: &serde_json::Value) -> Option<OutputMode> {
    let mode = OutputMode {width: u32::try_from(value["width"].as_u64()?).ok()?,
        height: u32::try_from(value["height"].as_u64()?).ok()?,
        mhz: u32::try_from(value["refresh"].as_u64()?).ok()?};
    // Match the existing managed mode protocol's bounds. Rounded legacy
    // timings or incomplete current mode rows are never exact evidence.
    (mode.width > 0 && mode.width <= 32768
        && mode.height > 0 && mode.height <= 32768
        && mode.mhz > 0 && mode.mhz <= 1_000_000).then_some(mode)
}

fn same_exact_mode_roster(old: &[OutputMode], current: &[OutputMode]) -> bool {
    if old.is_empty() || old.len() != current.len() { return false; }
    let keys = |modes: &[OutputMode]| {
        let mut exact: Vec<_> = modes.iter().map(|m| (m.width, m.height, m.mhz)).collect();
        exact.sort_unstable();
        exact
    };
    // Preserve duplicate multiplicity (ambiguous wire modes are not collapsed),
    // but do not mistake independent enumeration order for a timing change.
    keys(old) == keys(current)
}

/// Same hardware target, exact reviewed roster and same settled turn. A
/// later ticket can return to the same mode without being the reviewed turn.
pub(crate) fn same_mode_review(reviewed: &ModeSnapshot, current: &ModeSnapshot) -> bool {
    reviewed.generation != 0 && reviewed.generation == current.generation
        && is_external_connector_name(&reviewed.connector) && reviewed.connector == current.connector
        && reviewed.current == current.current
        && reviewed.current.is_some_and(|mode| reviewed.modes.contains(&mode))
        && same_exact_mode_roster(&reviewed.modes, &current.modes)
        && reviewed.automatic == current.automatic
        && reviewed.ticket == current.ticket
        && reviewed.phase == current.phase
        && matches!(current.phase, ModePhase::Idle | ModePhase::Confirmed | ModePhase::Reverted | ModePhase::Failed)
        && reviewed.remaining_ms == 0 && current.remaining_ms == 0
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn exact_active_sway_output<'a>(
    outputs: &'a serde_json::Value,
    snap: &ModeSnapshot,
) -> Option<&'a serde_json::Value> {
    let mode = snap.current?;
    if snap.generation == 0
        || !is_external_connector_name(&snap.connector)
        || !snap.modes.contains(&mode)
    {
        return None;
    }
    let output = super::panel_refresh::unique_active_sway_output(outputs.as_array()?, &snap.connector)?;
    if exact_sway_mode(&output["current_mode"]) != Some(mode) {
        return None;
    }
    // The guardian snapshot and this later independent Sway read must
    // describe the same advertised exact timings. A same-name reconnect or
    // a changed EDID/mode list may leave current_mode numerically unchanged
    // while the old selectable roster (or scale edit scope) is obsolete.
    let observed = output["modes"].as_array()?.iter()
        .map(exact_sway_mode).collect::<Option<Vec<_>>>()?;
    if !same_exact_mode_roster(&snap.modes, &observed) {
        return None;
    }
    Some(output)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn observed_legacy_mode(mode: OutputMode) -> Option<DisplayMode> {
    let legacy = DisplayMode::new(mode.width, mode.height, mode.mhz.checked_add(500)? / 1000);
    legacy.is_valid().then_some(legacy)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn same_managed_mode(old: &ModeSnapshot, new: &ModeSnapshot) -> bool {
    // Keep the same review identity through readback and rollback as at
    // enqueue, even when Auto and a manual selection use identical timings.
    old.generation != 0 && same_dock_scope(old, new)
        && new.current.is_some_and(|m| new.modes.contains(&m))
        && !matches!(new.phase, ModePhase::Unavailable | ModePhase::Applying | ModePhase::Preview)
        && !(new.phase == ModePhase::Confirmed && new.remaining_ms > 0)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn scoped_image_output(
    outputs: &serde_json::Value,
    source: &ModeSnapshot,
    id: &super::display_ergonomics::live_output::Identity,
) -> Option<super::display_ergonomics::live_output::Output> {
    use super::display_ergonomics::live_output::{parse, unique_image_output};
    if id.0 != source.connector { return None; }
    exact_active_sway_output(outputs, source)?;
    // Topology reads tolerate older replies without power. An image-scale
    // edit cannot carry its powered witness forward from the review.
    unique_image_output(&parse(outputs), id)
        .filter(|output| output.power == Some(true))
        .cloned()
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn scale_factors(previous:f64, wanted:f64, observed_filter:Option<&str>, needed:&str) -> Result<(i32,i32),String> {
    // Wayland fixed is 24.8. The old value must be exact; quantize the new
    // canvas policy once, exactly as encoded in the native request.
    let before=previous*256.0;
    let after=(wanted*256.0).round();
    if !matches!(needed,"nearest"|"smart"|"linear") || observed_filter!=Some(needed) {
        return Err("This filter change is not supported by the native output protocol".into());
    }
    if !(1.0..=65536.0).contains(&before) || before.fract()!=0.0 || !(1.0..=65536.0).contains(&after) {
        return Err("External scale is not representable".into());
    }
    if before==after {return Err("No physical scale change; profile was not relabelled".into());}
    Ok((before as i32,after as i32))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq)]
struct ValidatedScalePlan {
    from: i32,
    to: i32,
    filter: &'static str,
    previous_plan: ActiveOutputPlan,
    wanted_scaling: ScalingMode,
    disk_active_plan: Option<ActiveOutputPlan>,
    resulting_drift: Option<ObservedScaleDrift>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn disk_matches_saved_drift(disk: &DockStateMachine, connector: &str, saved: &ActiveOutputPlan, owner: Option<&str>) -> bool {
    if disk.active_plan.connector_id == connector
        && disk.active_profile_owner.as_deref() == owner
        && matches!(disk.active_plan.mode_state, DockMode::Docked { .. })
        && disk.active_plan.scaling != saved.scaling
    {
        return false;
    }
    match disk.saved_profiles.get(&profile_key(connector, owner)) {
        Some(profile) => {
            profile.connector_id == connector
                && profile.scaling == saved.scaling
                && profile.audio_sink == saved.audio_sink
                && profile.auto_hdr_preserved == saved.auto_hdr_preserved
        }
        None => owner.is_none() && saved.scaling == ScalingMode::Auto,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn validate_managed_scale_edit(
    plan: &ActiveOutputPlan,
    disk_before: &DockStateMachine,
    old: &ModeSnapshot,
    live_snap: &ModeSnapshot,
    before: &serde_json::Value,
    edit: &ScopedImageScale,
) -> Result<ValidatedScalePlan, String> {
    let reviewed = &edit.observed;
    if plan.managed_image_connector() != Some(old.connector.as_str())
        || !same_managed_mode(&edit.source, old)
        || !same_managed_mode(old, live_snap)
        || !scoped_image_output(before, old, &reviewed.id)
            .is_some_and(|s| s.same_image_as(reviewed))
    {
        return Err("Reviewed external output or dock preference changed".into());
    }
    let row = exact_active_sway_output(before, old).ok_or("Missing the reviewed physical mode")?;
    let prior_scale = reviewed.scale.ok_or("Missing exact previous scale")?;
    match &edit.kind {
        ScopedScaleKind::Confirmed => {
            if disk_before.active_plan() != &edit.previous
                || disk_before.active_profile_owner != edit.owner
                || reviewed.image_scale_for(&edit.previous).is_none()
            {
                return Err("Reviewed external output or dock preference changed".into());
            }
            let (factor, filter) = output_scale(plan)?;
            let (from, to) = scale_factors(prior_scale, factor, row["scale_filter"].as_str(), filter)?;
            Ok(ValidatedScalePlan {
                from,
                to,
                filter,
                previous_plan: edit.previous.clone(),
                wanted_scaling: plan.scaling,
                disk_active_plan: None,
                resulting_drift: None,
            })
        }
        ScopedScaleKind::DriftRecovery { drift } => {
            if edit.previous != drift.saved_plan
                || !disk_matches_saved_drift(disk_before, &old.connector, &drift.saved_plan, edit.owner.as_deref())
                || reviewed.image_scale_for(&drift.saved_plan).is_some()
                || classify_observed_scale_drift(&drift.saved_plan, old, before).as_ref() != Some(drift)
                || exact_representable_scale_256(prior_scale)
                    != exact_representable_scale_256(drift.observed_scale)
                || reviewed.scale_filter != Some(drift.observed_filter)
            {
                return Err("Reviewed external scale drift or dock preference changed".into());
            }
            let (factor, filter) = output_scale(plan)?;
            let (from, to) = scale_factors(prior_scale, factor, row["scale_filter"].as_str(), filter)?;
            let disk_active_plan = (disk_before.active_plan() != &drift.saved_plan || disk_before.active_profile_owner != edit.owner)
                .then(|| disk_before.active_plan().clone());
            Ok(ValidatedScalePlan {
                from,
                to,
                filter,
                previous_plan: drift.saved_plan.clone(),
                wanted_scaling: plan.scaling,
                disk_active_plan,
                resulting_drift: None,
            })
        }
        ScopedScaleKind::RollbackObserved {
            target_scale,
            target_filter,
            restore_plan,
        } => {
            if disk_before.active_plan() != &edit.previous
                || disk_before.active_profile_owner != edit.owner
                || reviewed.image_scale_for(&edit.previous).is_none()
                || restore_plan.managed_image_connector() != Some(old.connector.as_str())
            {
                return Err("Rollback external output or dock preference changed".into());
            }
            let filter = image_filter_name(*target_filter);
            let (from, to) = scale_factors(prior_scale, *target_scale, row["scale_filter"].as_str(), filter)?;
            Ok(ValidatedScalePlan {
                from,
                to,
                filter,
                previous_plan: edit.previous.clone(),
                wanted_scaling: restore_plan.scaling,
                disk_active_plan: None,
                resulting_drift: Some(ObservedScaleDrift {
                    saved_plan: restore_plan.clone(),
                    observed_scale: *target_scale,
                    observed_filter: *target_filter,
                }),
            })
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn apply_managed_scale(plan:&ActiveOutputPlan, disk_before:&DockStateMachine,
    old:&ModeSnapshot, before:&serde_json::Value, edit:&ScopedImageScale,
) -> Result<(ModeSnapshot,DockStateMachine,Option<ObservedScaleDrift>,(f64,&'static str)),String> {
    use crate::odin_sway::output_mode;
    let owner = edit.owner.as_ref().ok_or("External profile owner unavailable")?;
    if output_mode::profile_owner(old).as_ref() != Some(owner) {
        return Err("External profile owner changed".into());
    }
    let validated = validate_managed_scale_edit(
        plan,
        disk_before,
        old,
        &output_mode::snapshot(),
        before,
        edit,
    )?;
    let path=DockStateMachine::default_store_path().ok_or("Dock profile path unavailable")?;
    let mode=old.current.ok_or("Missing exact external mode")?;
    let mut staged=None;
    let after=output_mode::apply_scale(old,validated.from,validated.to,validated.filter,|ticket,generation| {
        let mut store=DockStateMachine::read_confirmable_store(&path).map_err(|e|e.to_string())?;
        if &store!=disk_before || store.pending_mode_save.is_some() || store.pending_scale_save.is_some() {
            return Err("Dock preference changed before scale save".into());
        }
        let journal=PendingScaleSave{
            ticket,generation,source_generation:old.generation,mode:mode.into(),
            previous:validated.previous_plan.clone(),
            profile:store.saved_profiles.get(&profile_key(&old.connector, Some(owner))).cloned(),
            owner: Some(owner.clone()), disk_active_owner: store.active_profile_owner.clone(),
            wanted:validated.wanted_scaling,
            disk_active_plan:validated.disk_active_plan.clone(),
        };
        store.pending_scale_save=Some(journal.clone());
        store.save_to_path(&path).map_err(|e|e.to_string())?;
        staged=Some(journal);
        Ok(())
    })?;
    let journal=staged.ok_or("Scale receipt has no staged preference")?;
    let mut store=DockStateMachine::read_confirmable_store(&path).map_err(|e|e.to_string())?;
    if store.pending_scale_save.as_ref()!=Some(&journal) {return Err("Scale journal independently changed".into());}
    let latest=output_mode::snapshot();
    if latest.generation==0 || latest.phase==ModePhase::Unavailable {
        return Err("Final scale receipt observed; preference recovery pending a live review".into());
    }
    let committed=if same_dock_scope(&after,&latest) && output_mode::profile_owner(&latest).as_ref() == Some(owner) {store.settle_scale_save(&journal,&latest)}
        else {store.pending_scale_save=None;false};
    store.save_to_path(&path).map_err(|e|e.to_string())?;
    if !committed {return Err("Scale preference not promoted: scope or saved profile changed".into());}
    Ok((after,store,validated.resulting_drift,(f64::from(validated.to)/256.0,validated.filter)))
}

/// The saved active plan can describe a previous connection. On an
/// unverified or recovery path, project only live modes without updating
/// saved profiles from the transient plan (including on detach).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn show_observed_dock_plan(
    dock: &mut DockStateMachine,
    probes: &[ExternalDisplayProbe],
    outputs: Option<&serde_json::Value>,
) {
    let mut observed = dock.clone();
    let active_external = match &dock.active_plan.mode_state {
        DockMode::Docked { connector_id }
            if connector_id == &dock.active_plan.connector_id
                && is_external_connector_name(connector_id) =>
        {
            Some(connector_id.as_str())
        }
        _ => None,
    };
    let verified_mode = |probe: &ExternalDisplayProbe| -> Option<DisplayMode> {
        if !probe.connected || !is_external_connector_name(&probe.connector_id) {
            return None;
        }
        let output = super::panel_refresh::unique_active_sway_output(
            outputs?.as_array()?,
            &probe.connector_id,
        )?;
        let mode = exact_sway_mode(&output["current_mode"])?;
        // Do not resurrect a stale rounded timing after the managed receipt
        // was rejected. Evidence is from this powered connector's own roster.
        if !output["modes"]
            .as_array()?
            .iter()
            .any(|row| exact_sway_mode(row) == Some(mode))
        {
            return None;
        }
        observed_legacy_mode(mode)
    };
    let current = active_external
        .and_then(|connector| {
            probes
                .iter()
                .filter(|probe| probe.connector_id == connector)
                .find_map(|probe| verified_mode(probe).map(|mode| (probe, mode)))
        })
        .or_else(|| {
            probes
                .iter()
                .find_map(|probe| verified_mode(probe).map(|mode| (probe, mode)))
        });
    observed.reconcile_hotplug(
        current
            .map(|(probe, _)| std::slice::from_ref(probe))
            .unwrap_or_default(),
    );
    dock.active_plan = observed.active_plan;
    if let Some((_, mode)) = current {
        dock.active_plan.display_mode = mode;
    } else if dock.active_plan.connector_id == HANDHELD_CONNECTOR
        && matches!(dock.active_plan.mode_state, DockMode::Handheld)
    {
        // Already handheld? Hotplug reconciliation leaves the previous
        // presentation intact. Rebase on the preference for each observation
        // so an earlier DSI timing cannot stand in for missing current evidence.
        let mut mode = dock.handheld_plan.display_mode;
        if let Some(mhz) = outputs.and_then(super::panel_refresh::observed_native_panel_mhz) {
            mode.refresh_hz = mhz.saturating_add(500) / 1000;
        }
        dock.active_plan.display_mode = mode;
    }
}

// Unknown owner must never borrow a persisted connector-name preference.
// Keep observed route pinning/timing, but start the presentation from an
// empty external store; none of this transient state is saved.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn show_unowned_dock_plan(dock: &mut DockStateMachine, probes: &[ExternalDisplayProbe],
    outputs: Option<&serde_json::Value>) {
    let mut neutral = DockStateMachine::with_defaults();
    neutral.handheld_plan = dock.handheld_plan.clone();
    neutral.active_plan = neutral.handheld_plan.clone();
    if let Some(connector) = dock.active_plan.managed_image_connector() {
        neutral.active_plan = ActiveOutputPlan {
            mode_state: DockMode::Docked { connector_id: connector.to_owned() },
            connector_id: connector.to_owned(),
            display_mode: DisplayMode::EXTERNAL_1080P_60,
            scaling: ScalingMode::Auto,
            audio_sink: format!("hdmi-dp-{}", connector.to_ascii_lowercase()),
            auto_hdr_preserved: false,
        };
    }
    show_observed_dock_plan(&mut neutral, probes, outputs);
    dock.active_plan = neutral.active_plan;
    dock.active_profile_owner = None;
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn owned_profile_drift(dock: &DockStateMachine, disk: &DockStateMachine,
    snap: &ModeSnapshot, outputs: &serde_json::Value) -> Option<ObservedScaleDrift> {
    let owner = dock.active_profile_owner()?;
    disk.saved_profiles.get(&profile_key(&snap.connector, Some(owner)))?;
    classify_observed_scale_drift(dock.active_plan(), snap, outputs)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn refresh_dock_linux() -> (DockStateMachine, Vec<ExternalDisplayProbe>) {
    use crate::odin_sway::output_mode;
    if !live_dock_session() { return (DockStateMachine::with_defaults(), Vec::new()); }
    // The same adapter mutex serializes preview, persistence, scale edits and
    // hotplug poll. Read-only polling never reapplies a rounded saved mode.
    let mut state = managed_mode_adapter::STATE.lock().unwrap_or_else(|e| e.into_inner());
    let snap = output_mode::snapshot();
    let persisted = state.recover_for_refresh(&snap);
    let before = sway_outputs();
    state.observe_external_departure(&snap, before.as_ref().ok());
    let mut probes = probe_with_outputs(before.as_ref().ok());
    let mut receipt = DockReceipt::for_source(&snap);
    let mut dock = match persisted {
        Ok(dock) => dock,
        Err(err) => { receipt.detail = format!("Saved mode preference recovery pending: {err}");
            let _ = state.take_scale_edit(&snap);
            *RECEIPT.lock().unwrap_or_else(|e| e.into_inner()) = Some(receipt);
            drop(state);
            super::panel_refresh::observe_panel_outputs_background(before.as_ref().ok());
            let mut dock = DockStateMachine::load_from_disk();
            show_unowned_dock_plan(&mut dock, &probes, before.as_ref().ok());
            return (dock, probes); }
    };
    let disk_before = dock.clone();
    let edit = state.take_scale_edit(&snap);
    let verified = before.as_ref().ok().and_then(|all| exact_active_sway_output(all, &snap));
    let probed = probes.iter().find(|p| p.connector_id == snap.connector && p.connected && p.mode.is_some());
    if let (Ok(outputs), Some(output), Some(probe), Some(mode)) =
        (&before, verified, probed, snap.current.and_then(observed_legacy_mode))
    {
        receipt = receipt.with_observed_output(outputs);
        state.retain_observed_output(&mut receipt);
        receipt.detail = snap.detail.clone();
        let owner = output_mode::profile_owner(&snap);
        let selected = receipt.output_identity.is_some() && !state.blocked(&snap)
            && owner.as_ref().is_some_and(|owner| dock.select_owned_profile(probe, owner, mode));
        if !selected {
            receipt.output_identity = None;
            show_unowned_dock_plan(&mut dock, &probes, Some(outputs));
        }
        if selected {
            receipt.native_policy=output["scale"].as_f64().zip(output["scale_filter"].as_str().map(str::to_owned));
            for exact in snap.modes.iter().copied().filter_map(observed_legacy_mode) {
                if !receipt.modes.contains(&exact) { receipt.modes.push(exact); }
            }
            receipt.modes.sort_by_key(|m| (m.width, m.height, m.refresh_hz));
        }
        if state.blocked(&snap) {
            receipt.detail = "External mode preview or recovery in progress; old dock writes suspended".into();
        } else if receipt.output_identity.is_none() {
            receipt.detail = "External output identity not confirmed; no automatic mode or scale rewrite".into();
        } else {
            let previous = dock.clone();
            if let Some(edit) = edit {
                dock.set_active_scaling(edit.scale);
                let plan=dock.active_plan.clone();
                let result=before.as_ref().map_err(|e|e.clone()).and_then(|all|
                    apply_managed_scale(&plan,&disk_before,&snap,all,&edit));
                match result {
                    Ok((post,saved,resulting_drift,(applied_scale,filter)))=>{
                        dock=saved;
                        // Only the guardian's request-owned final acknowledgement
                        // bridges the reviewed source and its new generation.
                        let mut next=DockReceipt::for_source(&post);
                        // The committed scale turn was independently verified on
                        // this same powered identity before the guardian applied it.
                        next.output_identity = receipt.output_identity.clone();
                        state.retain_observed_output(&mut next);
                        next.modes=std::mem::take(&mut receipt.modes);
                        next.native_policy=Some((applied_scale,filter.to_owned()));
                        next.owned_scale=Some((snap.clone(),post.clone()));
                        if let Some(drift) = resulting_drift {
                            next.requested = None;
                            next.observed_drift = Some(drift);
                            next.detail = format!("{}: restored previous observed scale (ticket {})",
                                post.connector, post.ticket.unwrap_or_default());
                        } else {
                            next.requested = Some(plan);
                            next.observed_drift = None;
                            next.detail = format!("{}: native scale confirmed and saved (ticket {})",
                                post.connector, post.ticket.unwrap_or_default());
                        }
                        receipt=next;
                    }
                    Err(detail)=>{
                        receipt.detail=detail;
                        let latest = output_mode::snapshot();
                        if same_managed_mode(&snap, &latest) &&
                            output_mode::profile_owner(&latest) == owner {
                            dock=previous;
                        } else {
                            // A failed edit cannot present the previous
                            // external profile as the replacement's route.
                            receipt.output_identity=None;
                            let current=sway_outputs();
                            probes=probe_with_outputs(current.as_ref().ok());
                            dock=disk_before.clone();
                            show_unowned_dock_plan(&mut dock,&probes,current.as_ref().ok());
                        }
                    }
                }
            } else if output["scale"].as_f64().is_some_and(|v|
                policy_matches_observed(dock.active_plan(), v, output["scale_filter"].as_str())) {
                // Readback only; no drift retry and no mode/enable command.
                let exact = snap.current.unwrap();
                receipt.requested = Some(dock.active_plan.clone());
                receipt.detail = format!("{}: {}x{}@{}.{:03}Hz, {:?}", snap.connector, exact.width, exact.height,
                    exact.mhz/1000, exact.mhz%1000, dock.active_plan.scaling);
                // Preserve the pre-existing hotplug profile's observed metadata
                // for the image-scale controls, but only on a verified idle
                // same-generation route. Do not alter confirmed exact choices
                // or let a concurrent independent preference be overwritten.
                if dock != disk_before && dock.confirmed_modes == disk_before.confirmed_modes
                    && dock.pending_mode_save == disk_before.pending_mode_save && dock.pending_mode_save.is_none()
                    && same_managed_mode(&snap, &output_mode::snapshot())
                    && output_mode::profile_owner(&snap) == owner {
                    let saved = DockStateMachine::default_store_path().ok_or("Dock profile path unavailable".to_owned()).and_then(|path| {
                        let current = DockStateMachine::read_confirmable_store(&path).map_err(|e| e.to_string())?;
                        if current != disk_before { return Err("Dock preference independently changed".into()); }
                        dock.save_to_path(&path).map_err(|e| e.to_string())
                    });
                    if let Err(err) = saved { receipt.detail.push_str(&format!("; profile not saved: {err}")); }
                }
            } else if let Some(drift) = before.as_ref().ok().and_then(|all|
                owned_profile_drift(&dock, &disk_before, &snap, all)) {
                // Publish a separate drift witness without minting an applied
                // receipt or issuing any automatic scale/mode/DPMS write.
                let exact = snap.current.unwrap();
                receipt.observed_drift = Some(drift);
                receipt.detail = format!(
                    "{}: {}x{}@{}.{:03}Hz, observed scale drift (saved {:?}); manual recovery required",
                    snap.connector, exact.width, exact.height, exact.mhz/1000, exact.mhz%1000,
                    dock.active_plan.scaling
                );
            } else {
                receipt.detail = "External image scale not confirmed; no automatic mode or scale rewrite".into();
            }
        }
    } else {
        // Read-only hotplug presentation while a safe protocol/identity or
        // precise current mode is not established. No internal fallback write.
        show_unowned_dock_plan(&mut dock, &probes, before.as_ref().ok());
        receipt.detail = format!("Managed external output not confirmed: {}", snap.detail);
    }
    let mut last=RECEIPT.lock().unwrap_or_else(|e|e.into_inner());
    // Polling can republish this settled review, but cannot mint a new
    // lineage from an equal final scale, EDID or connector label.
    if receipt.owned_scale.is_none() && (receipt.requested.is_some() || receipt.observed_drift.is_some()) {
        if let Some((from,to))=last.as_ref()
            .filter(|r|r.output_identity==receipt.output_identity
                && r.requested==receipt.requested && r.observed_drift==receipt.observed_drift)
            .and_then(|r|r.owned_scale.as_ref()).filter(|(_,to)|
                receipt.source.as_ref().is_some_and(|s|same_dock_scope(s,to))) {
            receipt.owned_scale=Some((from.clone(),to.clone()));
        }
    }
    *last=Some(receipt);
    drop(last);
    drop(state);
    super::panel_refresh::observe_panel_outputs_background(before.as_ref().ok());
    (dock, probes)
}

#[cfg(all(target_os="linux", not(target_arch="aarch64")))]
pub(crate) fn refresh_dock_linux()
    -> (DockStateMachine,Vec<ExternalDisplayProbe>) {
    use std::time::{Duration,Instant};
    static LAST: std::sync::Mutex<Option<(ActiveOutputPlan,bool,Instant)>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e|e.into_inner());
    if !live_dock_session() {
        return (DockStateMachine::with_defaults(),Vec::new());
    }
    let edits=std::mem::take(&mut *EDITS.lock().unwrap_or_else(|e|e.into_inner()));
    let desired_edit = !edits.is_empty();
    let before = sway_outputs();
    let probes = probe_with_outputs(before.as_ref().ok());
    let previous = DockStateMachine::load_from_disk();
    let mut dock = previous.clone();
    dock.reconcile_hotplug(&probes);
    let mut note = None;
    for e in edits {
        match e {
            DockEdit::Scale(id,scale) if id == dock.active_plan.connector_id => dock.set_active_scaling(scale),
            DockEdit::Mode(id,mode) if id == dock.active_plan.connector_id &&
                matches!(dock.active_plan.mode_state,DockMode::Docked{..}) && mode.is_valid() => {
                dock.active_plan.display_mode = mode;
                if let Some(p)=dock.saved_profiles.get_mut(&id) { p.display_mode=mode; }
            }
            _ => note = Some("connector changed before applying preference"),
        }
    }
    let plan = dock.active_plan.clone();
    let is_external = matches!(plan.mode_state,DockMode::Docked { .. });
    let was_external = matches!(previous.active_plan.mode_state,DockMode::Docked{..})
        || last.as_ref().is_some_and(|(p,_,_)| matches!(p.mode_state,DockMode::Docked{..}));
    let changed = last.as_ref().is_none_or(|(p,_,_)| p != &plan);
    let retry = last.as_ref().is_some_and(|(_,ok,at)| !*ok && at.elapsed() >= Duration::from_secs(30));
    let mut receipt = dock_receipt();
    let drift = is_external && last.as_ref().is_some_and(|(p,ok,_)|p==&plan && *ok)
        && !before.as_ref().ok().and_then(|v|named_output(v,&plan.connector_id)).is_some_and(|o| {
            o["active"].as_bool()==Some(true) && mode_from_json(&o["current_mode"]).is_some_and(|(m,_)|m==plan.display_mode)
                && output_scale(&plan).is_ok_and(|(wanted,_)|o["scale"].as_f64().is_some_and(|v|(v-wanted).abs()<=1.0/120.0))
        });
    let should_route = (is_external || was_external || retry) && (changed || desired_edit || retry || drift);
    if should_route {
        let (ok,detail) = apply_route(&plan,|| match &before {
            Ok(outputs) => apply_external(&plan,outputs),
            Err(e) => Err(e.clone()),
        },focus_handheld);
        *last = Some((plan.clone(),ok,Instant::now()));
        receipt.detail = detail;
        if !ok && is_external { dock.reconcile_hotplug(&[]); }
        if ok || receipt.detail.ends_with("DSI-1 confirmed") { route_audio(dock.active_plan()); }
    } else if is_external && last.as_ref().is_some_and(|(p,ok,_)| p==&plan && !*ok) {
        dock.reconcile_hotplug(&[]); // retain the effective handheld plan until retry
    } else if !is_external && changed {
        *last = Some((plan.clone(),true,Instant::now()));
        receipt.detail = "No external display".into();
    }
    if dock != previous && let Err(e) = dock.save_to_disk() {
        receipt.detail.push_str(&format!("; profile not saved: {e}"));
    }
    receipt.requested=Some(plan.clone());
    receipt.modes.clear();
    if is_external && let Ok(all)=&before && let Some(o)=named_output(all,&plan.connector_id) {
        for (mode,_) in o["modes"].as_array().into_iter().flatten().filter_map(mode_from_json) {
            if !receipt.modes.contains(&mode) { receipt.modes.push(mode); }
        }
        receipt.modes.sort_by_key(|m|(m.width,m.height,m.refresh_hz));
    }
    if let Some(note)=note { receipt.detail.push_str(&format!("; {note}")); }
    *RECEIPT.lock().unwrap_or_else(|e|e.into_inner())=Some(receipt);
    (dock,probes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode_fixture(generation: u64, ticket: Option<u64>, current: OutputMode, phase: ModePhase, automatic: bool) -> ModeSnapshot {
        ModeSnapshot { generation, connector: "DP-1".into(), current: Some(current), modes: vec![
            OutputMode{width:1920,height:1080,mhz:59940}, OutputMode{width:1920,height:1080,mhz:60000}],
            automatic, ticket, phase, remaining_ms: 3000, detail: String::new() }
    }

    fn observed_dock_fixture(snap: &ModeSnapshot, serial: &str) -> serde_json::Value {
        let mode_row = |mode: OutputMode| serde_json::json!({
            "width":mode.width, "height":mode.height, "refresh":mode.mhz
        });
        serde_json::json!([{
            "name":snap.connector, "make":"Synthetic", "model":"Dock", "serial":serial,
            "active":true, "power":true, "current_mode":snap.current.map(mode_row),
            "modes":snap.modes.iter().copied().map(mode_row).collect::<Vec<_>>()
        }])
    }

    #[test]
    fn w53_m43h_dock_receipt_cannot_borrow_replacement_timing_or_roster() {
        use super::super::display_ergonomics::live_output::parse;
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let mut source = mode_fixture(7, Some(11), exact, ModePhase::Idle, false);
        source.remaining_ms = 0;
        let original = observed_dock_fixture(&source, "PANEL-A");
        let receipt = DockReceipt::for_source(&source).with_observed_output(&original);
        let read = |receipt: &DockReceipt, raw| receipt.image_output_generation(&parse(raw)[0]);
        assert_eq!(read(&receipt, &original), Some(7));
        assert!(receipt.same_image_scope(&receipt));

        let mut reordered = original.clone();
        reordered[0]["modes"].as_array_mut().unwrap().reverse();
        let current = DockReceipt::for_source(&source).with_observed_output(&reordered);
        assert_eq!(read(&current, &reordered), Some(7));
        assert!(receipt.same_image_scope(&current));

        // Independent Sway can report the replacement before the previous
        // guardian generation has retired. Matching port and timing aren't enough.
        let replacement = observed_dock_fixture(&source, "PANEL-B");
        let replaced = DockReceipt::for_source(&source).with_observed_output(&replacement);
        assert_eq!(read(&receipt, &replacement), None);
        assert_eq!(read(&replaced, &original), None);
        assert!(!receipt.same_image_scope(&replaced));

        let mut other = original.clone();
        other[0]["name"] = "HDMI-A-1".into();
        assert_eq!(read(&receipt, &other), None);
        let mut stale_roster = original.clone();
        stale_roster[0]["modes"].as_array_mut().unwrap().pop();
        let mut unpowered = original.clone();
        unpowered[0]["power"] = false.into();
        let mut duplicate = original.clone();
        let mut inactive = original[0].clone();
        inactive["active"] = false.into();
        duplicate.as_array_mut().unwrap().push(inactive);
        for unsafe_observation in [stale_roster, unpowered, duplicate, observed_dock_fixture(&source, "unknown")] {
            let unbound = DockReceipt::for_source(&source).with_observed_output(&unsafe_observation);
            assert_eq!(read(&unbound, &original), None);
            assert!(!receipt.same_image_scope(&unbound));
        }

        let replug = ModeSnapshot { generation: 8, ..source.clone() };
        assert_eq!(read(&receipt.clone().for_current(&replug), &original), None);
        let new = DockReceipt::for_source(&replug).with_observed_output(&original);
        assert_eq!(read(&new, &original), Some(8));
        assert!(!receipt.same_image_scope(&new));
    }

    #[test]
    fn w53_m43h_dock_poll_waits_for_a_new_generation_after_stable_replacement() {
        use super::super::display_ergonomics::live_output::parse;
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let mut source = mode_fixture(7, None, exact, ModePhase::Idle, false);
        source.remaining_ms = 0;
        let a = observed_dock_fixture(&source, "PANEL-A");
        let b = observed_dock_fixture(&source, "PANEL-B");
        let mut neighbor = a[0].clone();
        neighbor["name"] = "HDMI-A-1".into();
        let swap_order = serde_json::json!([neighbor, a[0]]);
        let mut proof = DockOutputIdentity::new();
        let mut poll = |source: &ModeSnapshot, rows: &serde_json::Value| {
            let mut receipt = DockReceipt::for_source(source).with_observed_output(rows);
            proof.retain(&mut receipt);
            let output = parse(rows).into_iter().find(|o| o.id.0 == source.connector).unwrap();
            receipt.image_output_generation(&output)
        };
        assert_eq!(poll(&source, &a), Some(7));
        assert_eq!(poll(&source, &swap_order), Some(7));
        assert_eq!(poll(&source, &b), None, "same generation cannot rebind to a replacement");
        assert_eq!(poll(&source, &a), None, "late first-output read cannot resurrect the generation");
        assert_eq!(poll(&source, &b), None);
        let next = ModeSnapshot { generation: 8, ..source.clone() };
        assert_eq!(poll(&next, &b), Some(8));
        assert_eq!(poll(&source, &a), None, "a late prior generation cannot replace the new proof");
        assert_eq!(poll(&next, &b), Some(8));
    }

    fn dock_scope_after_poll(
        proof: &mut DockOutputIdentity, source: &ModeSnapshot, rows: Option<&serde_json::Value>,
    ) -> Option<u64> {
        proof.observe_departure(source, rows);
        let rows = rows?;
        let mut receipt = DockReceipt::for_source(source).with_observed_output(rows);
        proof.retain(&mut receipt);
        use super::super::display_ergonomics::live_output::parse;
        let outputs = parse(rows);
        let output = outputs.iter().find(|o| o.id.0 == source.connector)?;
        receipt.image_output_generation(output)
    }

    #[test]
    fn w53_m46d_dock_departure_retires_same_serial_late_roster() {
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let mut original = mode_fixture(7, None, exact, ModePhase::Idle, false);
        original.remaining_ms = 0;
        let target = observed_dock_fixture(&original, "DISPLAY-A");
        let dsi_only = serde_json::json!([{
            "name":"DSI-1", "active":true, "power":true,
            "current_mode":{"width":1080, "height":1920, "refresh":120088}
        }]);
        let mut inactive = target.clone();
        inactive[0]["active"] = false.into();
        let reconnected = ModeSnapshot { generation: 8, ..original.clone() };
        for disconnected in [&dsi_only, &inactive] {
            let mut proof = DockOutputIdentity::new();
            assert_eq!(dock_scope_after_poll(&mut proof, &original, Some(&target)), Some(7));
            assert_eq!(dock_scope_after_poll(&mut proof, &original, Some(disconnected)), None);
            assert_eq!(dock_scope_after_poll(&mut proof, &original, Some(&target)), None,
                "same serial and mode are not continuity after a witnessed departure");
            assert_eq!(dock_scope_after_poll(&mut proof, &reconnected, Some(&target)), Some(8));
            assert_eq!(dock_scope_after_poll(&mut proof, &original, Some(disconnected)), None);
            assert_eq!(dock_scope_after_poll(&mut proof, &reconnected, Some(&target)), Some(8));
        }

        // A positive read can precede the first validated receipt for the route.
        let mut proof = DockOutputIdentity::new();
        assert_eq!(dock_scope_after_poll(&mut proof, &original, Some(&dsi_only)), None);
        assert_eq!(dock_scope_after_poll(&mut proof, &original, Some(&target)), None);
        assert_eq!(dock_scope_after_poll(&mut proof, &reconnected, Some(&target)), Some(8));
    }

    #[test]
    fn w53_m46d_dock_temporary_unknown_does_not_retire_live_mode_generation() {
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let mut source = mode_fixture(7, None, exact, ModePhase::Idle, false);
        source.remaining_ms = 0;
        let target = observed_dock_fixture(&source, "DISPLAY-A");
        let mut off = target.clone();
        off[0]["power"] = false.into();
        let mut malformed = serde_json::json!([{"name":"DSI-1","active":true}]);
        malformed.as_array_mut().unwrap().push(serde_json::json!({"active":false}));
        let mut inactive_twin = target[0].clone();
        inactive_twin["active"] = false.into();
        let ambiguous = serde_json::json!([target[0], inactive_twin]);
        let empty = serde_json::json!([]);

        let mut proof = DockOutputIdentity::new();
        assert_eq!(dock_scope_after_poll(&mut proof, &source, Some(&target)), Some(7));
        for weak in [None, Some(&empty), Some(&off), Some(&malformed), Some(&ambiguous)] {
            assert_eq!(dock_scope_after_poll(&mut proof, &source, weak), None);
            assert_eq!(dock_scope_after_poll(&mut proof, &source, Some(&target)), Some(7));
        }
        let unavailable = unavailable_mode_snapshot("no guardian sample");
        let dsi_only = serde_json::json!([{"name":"DSI-1","active":true}]);
        assert_eq!(dock_scope_after_poll(&mut proof, &unavailable, Some(&dsi_only)), None);
        assert_eq!(dock_scope_after_poll(&mut proof, &source, Some(&target)), None);
    }


    #[test]
    fn m52n_stable_replacement_with_near_refresh_retires_old_generation_before_exact_receipt() {
        let low = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let high = OutputMode { mhz: 60_000, ..low };
        let old = ModeSnapshot { remaining_ms: 0, ..mode_fixture(7, None, low, ModePhase::Idle, false) };
        let new = ModeSnapshot { generation: 8, current: Some(high), ..old.clone() };
        let a = observed_dock_fixture(&old, "PHYSICAL-A");
        let b = observed_dock_fixture(&new, "PHYSICAL-B");
        assert_eq!(observed_legacy_mode(low), observed_legacy_mode(high));
        assert!(exact_active_sway_output(&b, &old).is_none(),
            "independent B's live timing cannot establish the old exact guardian scope");
        let mut fence = DockOutputIdentity::new();
        assert_eq!(dock_scope_after_poll(&mut fence, &old, Some(&a)), Some(7));
        let mut unpowered = b.clone();
        unpowered[0]["power"] = false.into();
        let mut unknown_serial = b.clone();
        unknown_serial[0]["serial"] = "unknown".into();
        let mut malformed = b.clone();
        malformed[0]["modes"] = serde_json::json!([]);
        let mut inactive_twin = b[0].clone();
        inactive_twin["active"] = false.into();
        let ambiguous = serde_json::json!([b[0], inactive_twin]);
        for weak in [None, Some(&unpowered), Some(&unknown_serial), Some(&malformed), Some(&ambiguous)] {
            assert_eq!(dock_scope_after_poll(&mut fence, &old, weak), None);
            assert_eq!(dock_scope_after_poll(&mut fence, &old, Some(&a)), Some(7),
                "unknown/power/ambiguous timing is not positive replacement proof");
        }
        // The very same physical panel could legitimately change its exact mode.
        let same_panel = observed_dock_fixture(&new, "PHYSICAL-A");
        assert_eq!(dock_scope_after_poll(&mut fence, &old, Some(&same_panel)), None);
        assert_eq!(dock_scope_after_poll(&mut fence, &old, Some(&a)), Some(7));
        // B is stable, active, powered and its independent own mode is advertised.
        // A disconnect need not have been sampled: the stable serial establishes it.
        assert_eq!(dock_scope_after_poll(&mut fence, &old, Some(&b)), None);
        assert!(fence.retired(old.generation), "replacement evidence must retire old generation even when exact timings differ");
        assert_eq!(dock_scope_after_poll(&mut fence, &old, Some(&a)), None,
            "late A receipt must not revive old mode selection or scale control");
        assert_eq!(dock_scope_after_poll(&mut fence, &new, Some(&b)), Some(8));
        assert_eq!(dock_scope_after_poll(&mut fence, &old, Some(&a)), None);
        assert_eq!(dock_scope_after_poll(&mut fence, &new, Some(&b)), Some(8),
            "late A cannot retire a genuinely new B generation");
    }

    #[test]
    fn m52n_pending_old_manual_preference_and_fresh_auto_reselect_are_owner_scoped() {
        let now = std::time::Instant::now();
        let low = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let high = OutputMode { mhz: 60_000, ..low };
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let probe = ExternalDisplayProbe {connector_id:"DP-1".into(), connected:true,
            mode:observed_legacy_mode(low), hdr_active:false};
        let mut store = DockStateMachine::with_defaults();
        assert!(store.select_owned_profile(&probe, &a, probe.mode.unwrap()));
        store.set_active_scaling(ScalingMode::Fit);
        store.set_preferred_audio_sink("mock-audio-a");
        let prior = ConfirmedOutputMode { generation: 7, connector: "DP-1".into(),
            mode: low.into(), automatic:false, owner:Some(a.clone()) };
        store.record_confirmed_mode(prior.clone());
        let a_before = store.saved_profiles[&profile_key("DP-1",Some(&a))].clone();
        let a_idle = ModeSnapshot { remaining_ms:0, ..mode_fixture(7,None,low,ModePhase::Idle,false) };
        let mut old = ModeTransaction::prepare(&a_idle,7,Some(high),now).unwrap();
        old.ticket = 31; old.owner = Some(a.clone());
        let a_preview = mode_fixture(7,Some(31),high,ModePhase::Preview,false);
        assert!(old.may_confirm(&a_preview,now));
        old.confirm_requested = true;
        let a_pending = ModeSnapshot { phase:ModePhase::Confirmed, ..a_preview.clone() };
        let a_candidate = old.confirmed_record(&a_pending,now).unwrap();
        store.stage_mode_save(31,a_candidate).unwrap();
        let old_journal = store.pending_mode_save.clone().unwrap();
        assert!(!mode_save_finalized(&old_journal,&a_pending));
        store.select_owned_handheld();
        let b_idle = ModeSnapshot { remaining_ms:0, ..mode_fixture(8,None,high,ModePhase::Idle,false) };
        assert!(!same_mode_review(&a_idle,&b_idle));
        let b_old_ticket = ModeSnapshot { remaining_ms:0, ..mode_fixture(8,Some(31),high,ModePhase::Confirmed,false) };
        assert!(!mode_save_finalized(&old_journal,&b_old_ticket));
        assert!(store.select_owned_profile(&probe,&b,observed_legacy_mode(high).unwrap()));
        assert_eq!(store.active_plan.scaling, ScalingMode::Auto);
        store.set_preferred_audio_sink("mock-audio-b");
        let b_before = store.active_plan.clone();
        let encoded = serde_json::to_string(&store).unwrap();
        let mut store:DockStateMachine = serde_json::from_str(&encoded).unwrap();
        assert!(store.settle_mode_save(&old_journal,false));
        assert_eq!(store.confirmed_modes.get(&profile_key("DP-1",Some(&a))),Some(&prior));
        assert_eq!(store.saved_profiles[&profile_key("DP-1",Some(&a))],a_before);
        assert_eq!(store.active_plan,b_before);
        assert!(store.confirmed_modes.get(&profile_key("DP-1",Some(&b))).is_none());

        let mut fresh = ModeTransaction::prepare(&b_idle,8,None,now).unwrap();
        fresh.ticket = 32; fresh.owner = Some(b.clone());
        let b_preview = mode_fixture(8,Some(32),low,ModePhase::Preview,true);
        assert!(fresh.may_confirm(&b_preview,now));
        assert!(!fresh.may_confirm(&ModeSnapshot { automatic:false, ..b_preview.clone() },now));
        fresh.confirm_requested = true;
        let b_pending = ModeSnapshot { phase:ModePhase::Confirmed, ..b_preview.clone() };
        let candidate = fresh.confirmed_record(&b_pending,now).unwrap();
        store.stage_mode_save(32,candidate.clone()).unwrap();
        let journal = store.pending_mode_save.clone().unwrap();
        let a_late_final = ModeSnapshot { remaining_ms:0, ..a_pending.clone() };
        assert!(!mode_save_finalized(&journal,&a_late_final));
        assert!(!mode_save_finalized(&journal,&b_pending));
        let exact = ModeSnapshot { remaining_ms:0, ..b_pending.clone() };
        assert!(!mode_save_finalized(&journal,&ModeSnapshot { automatic:false, ..exact.clone() }));
        assert!(!mode_save_finalized(&journal,&ModeSnapshot { current:Some(high), ..exact.clone() }));
        assert!(mode_save_finalized(&journal,&exact));
        assert!(!store.settle_mode_save(&old_journal,false), "late old settlement cannot consume B's new intention");
        assert!(store.settle_mode_save(&journal,true));
        assert_eq!(store.confirmed_modes.get(&profile_key("DP-1",Some(&a))),Some(&prior));
        assert_eq!(store.confirmed_modes.get(&profile_key("DP-1",Some(&b))),Some(&candidate));
        assert!(candidate.automatic && candidate.mode.mhz == 59_940);
        assert_eq!(store.active_profile_owner(),Some(b.as_str()));
        assert_eq!(store.active_plan.audio_sink,"mock-audio-b");
        assert_eq!(store.active_plan.scaling,ScalingMode::Auto);
    }

    #[test]
    fn w38_dock_status_retires_old_success_and_errors_after_mode_or_connection_change() {
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let mut source = mode_fixture(7, Some(11), exact, ModePhase::Confirmed, false);
        source.remaining_ms = 0;
        let receipt = DockReceipt {
            requested: Some(ActiveOutputPlan {
                connector_id: "DP-1".into(),
                mode_state: DockMode::Docked { connector_id: "DP-1".into() },
                display_mode: DisplayMode::EXTERNAL_1080P_60,
                ..ActiveOutputPlan::default_handheld()
            }),
            modes: vec![DisplayMode::EXTERNAL_1080P_60],
            detail: "DP-1: confirmed".into(),
            ..DockReceipt::for_source(&source).with_observed_output(&observed_dock_fixture(&source, "PANEL-A"))
        };
        assert!(receipt.clone().for_current(&source).requested.is_some());
        assert!(receipt.same_image_scope(&DockReceipt::for_source(&source)
            .with_observed_output(&observed_dock_fixture(&source, "PANEL-A"))));
        assert!(!receipt.same_image_scope(&DockReceipt::default()));
        assert_eq!(receipt.requested.as_ref().unwrap().managed_image_connector(), Some("DP-1"));
        let mut not_docked = receipt.requested.clone().unwrap();
        not_docked.mode_state = DockMode::Handheld;
        assert_eq!(not_docked.managed_image_connector(), None);
        let mut wrong_connector = receipt.requested.clone().unwrap();
        wrong_connector.connector_id = "HDMI-A-1".into();
        assert_eq!(wrong_connector.managed_image_connector(), None);
        let mut internal = receipt.requested.clone().unwrap();
        internal.connector_id = "DSI-1".into();
        internal.mode_state = DockMode::Docked { connector_id: "DSI-1".into() };
        assert_eq!(internal.managed_image_connector(), None);
        let lost = unavailable_mode_snapshot("guardian disconnected");
        let replug = ModeSnapshot { generation: 8, ..source.clone() };
        let mode_change = ModeSnapshot {
            current: Some(OutputMode { mhz: 60_000, ..exact }),
            ..source.clone()
        };
        let new_ticket = ModeSnapshot { ticket: Some(12), ..source.clone() };
        let withdrawn = ModeSnapshot { modes: vec![], ..source.clone() };
        let auto = ModeSnapshot { automatic: true, ..source.clone() };
        assert!(same_managed_mode(&source, &source));
        for changed in [lost, replug, mode_change, new_ticket, withdrawn, auto] {
            assert!(!same_managed_mode(&source, &changed));
            assert!(!receipt.same_image_scope(&DockReceipt::for_source(&changed)
                .with_observed_output(&observed_dock_fixture(&changed, "PANEL-A"))));
            let status = receipt.clone().for_current(&changed);
            assert!(status.requested.is_none());
            assert!(status.modes.is_empty());
            assert!(!status.detail.contains("DP-1:"));
            let old_error = DockReceipt {
                detail: "old output failure".into(),
                ..DockReceipt::for_source(&source)
            };
            assert_eq!(old_error.clone().for_current(&source).detail, "old output failure");
            assert!(!old_error.for_current(&changed).detail.contains("old output failure"));
        }
    }

    #[test]
    fn w51_settings_and_dock_share_read_only_outputs_without_losing_the_panel() {
        use super::super::{display_ergonomics::live_output, panel_refresh};
        let bin = Path::new("bundle/libexec/sway-rotation/swaymsg");
        let read = panel_refresh::build_sway_get_outputs_command(bin, None);
        assert_eq!(read.get_program(), bin.as_os_str());
        assert!(read.get_args().eq(["-t", "get_outputs", "-r"].map(std::ffi::OsStr::new)));
        assert!(read.get_envs().next().is_none());

        let reply = serde_json::json!([
            {"name":"DSI-1","active":true,"power":true,"transform":"90",
             "current_mode":{"width":1080,"height":1920,"refresh":120088}},
            {"name":"DP-1","active":false}
        ]);
        let outputs = live_output::parse(&reply);
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].id.0, HANDHELD_CONNECTOR);
        assert_eq!(outputs[0].mode, Some((1080, 1920, 120088)));
        assert!(parse_sway_get_outputs_external(&reply.to_string()).is_empty());
    }

    #[test]
    fn w51_unverified_redock_cannot_publish_a_cached_or_ambiguous_mode() {
        let mut dock = DockStateMachine::with_defaults();
        let handheld = dock.active_plan.clone();
        let dp = serde_json::json!({"name":"DP-1","active":true,"power":true,
            "current_mode":{"width":3840,"height":2160,"refresh":59940}});
        let parse = |rows: serde_json::Value| parse_sway_get_outputs_external(&rows.to_string());
        dock.reconcile_hotplug(&parse(serde_json::json!([dp])));
        dock.set_active_scaling(ScalingMode::Fit);
        let saved = dock.saved_profiles.clone();
        let stale = serde_json::json!({"name":"DP-1","active":false,"hdr":true,
            "current_mode":{"width":1920,"height":1080,"refresh":60000},
            "modes":[{"width":1920,"height":1080,"refresh":60000}]});
        for outputs in [
            serde_json::json!([dp, stale]), serde_json::json!([stale, dp]),
            serde_json::json!([stale]), serde_json::json!([]),
        ] {
            let probes = parse(outputs.clone());
            assert!(probes.is_empty());
            show_observed_dock_plan(&mut dock, &probes, Some(&outputs));
            assert_eq!(dock.active_plan, handheld);
            assert_eq!(dock.saved_profiles, saved);
        }
        let mut reconnected = stale;
        reconnected["active"] = true.into();
        let outputs = serde_json::json!([reconnected]);
        show_observed_dock_plan(&mut dock, &parse(outputs.clone()), Some(&outputs));
        assert_eq!(dock.active_plan.scaling, ScalingMode::Fit);
        assert_eq!(dock.active_plan.display_mode, DisplayMode::new(1920, 1080, 60));
        assert_eq!(dock.saved_profiles, saved);
        reconnected["power"] = false.into();
        let outputs = serde_json::json!([reconnected]);
        show_observed_dock_plan(&mut dock, &parse(outputs.clone()), Some(&outputs));
        assert_eq!(dock.active_plan, handheld);
        assert_eq!(dock.saved_profiles, saved);
    }

    #[test]
    fn w52_observed_dock_return_prefers_verified_dsi_to_old_external_or_saved_rate() {
        use serde_json::json;
        let mut dock = DockStateMachine::with_defaults();
        let tv = json!({"name":"DP-1","active":true,"power":true,"model":"Same Name",
            "current_mode":{"width":3840,"height":2160,"refresh":59940},
            "modes":[{"width":3840,"height":2160,"refresh":59940}]});
        let panel = json!({"name":"DSI-1","active":true,"power":true,"model":"Same Name",
            "current_mode":{"width":1080,"height":1920,"refresh":59940},
            "modes":[{"width":1080,"height":1920,"refresh":59940}]});
        let probes = |outputs: &serde_json::Value| parse_sway_get_outputs_external(&outputs.to_string());
        let both = json!([tv, panel]);
        let old_probes = probes(&both);
        dock.reconcile_hotplug(&old_probes);
        dock.set_active_scaling(ScalingMode::Fit);
        let saved = dock.saved_profiles.clone();
        let handheld = dock.handheld_plan.clone();
        show_observed_dock_plan(&mut dock, &old_probes, Some(&both));
        assert_eq!(dock.active_plan.connector_id, "DP-1");
        assert_eq!(dock.active_plan.display_mode, DisplayMode::new(3840, 2160, 60));

        // The old 59.940 timing no longer exists in the TV roster. Nominal
        // 60 Hz is not an exact substitute even though both labels round to 60.
        let mut changed = tv.clone();
        changed["modes"][0]["refresh"] = 60000.into();
        let mut disconnected = old_probes.clone();
        disconnected[0].connected = false;
        for (outputs, evidence) in [
            (json!([panel]), &old_probes),
            (json!([changed, panel]), &old_probes),
            (json!([tv, {"name":"DP-1","active":false}, panel]), &old_probes),
            (both, &disconnected),
        ] {
            show_observed_dock_plan(&mut dock, evidence, Some(&outputs));
            assert_eq!(dock.active_plan.mode_state, DockMode::Handheld);
            assert_eq!(dock.active_plan.connector_id, HANDHELD_CONNECTOR);
            assert_eq!(dock.active_plan.display_mode.refresh_hz, 60);
            assert_eq!(dock.handheld_plan, handheld);
            assert_eq!(dock.saved_profiles, saved);
        }
        // Never retain the runtime external or DSI mode from an earlier poll.
        show_observed_dock_plan(&mut dock, &old_probes, None);
        assert_eq!(dock.active_plan, handheld);
        assert_eq!(dock.saved_profiles, saved);

        let live = json!([panel]);
        let mut dark = panel.clone();
        dark["power"] = false.into();
        let mut stale = panel.clone();
        stale["modes"][0]["refresh"] = 60000.into();
        for unverified in [
            json!([dark]),
            json!([panel, {"name":"DSI-1","active":false}]),
            json!([stale]),
        ] {
            show_observed_dock_plan(&mut dock, &old_probes, Some(&live));
            assert_eq!(dock.active_plan.display_mode, DisplayMode::new(1920, 1080, 60));
            show_observed_dock_plan(&mut dock, &old_probes, Some(&unverified));
            assert_eq!(dock.active_plan, handheld);
            assert_eq!(dock.handheld_plan, handheld);
            assert_eq!(dock.saved_profiles, saved);
        }
    }

    #[test]
    fn w38_sway_mode_readback_requires_the_same_active_supported_exact_mode() {
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let snap = mode_fixture(7, None, exact, ModePhase::Idle, false);
        let mut outputs = serde_json::json!([{
            "name": "DP-1", "active": true, "power": true,
            "current_mode": { "width": 1920, "height": 1080, "refresh": 59_940 },
            "modes": [
                {"width": 1920, "height": 1080, "refresh": 59_940},
                {"width": 1920, "height": 1080, "refresh": 60_000}
            ]
        }]);
        assert!(exact_active_sway_output(&outputs, &snap).is_some());
        outputs[0]["current_mode"]["refresh"] = 60_000.into();
        assert!(exact_active_sway_output(&outputs, &snap).is_none());
        outputs[0]["current_mode"]["refresh"] = 59_940.into();
        outputs[0]["power"] = false.into();
        assert!(exact_active_sway_output(&outputs, &snap).is_none());
        outputs[0]["power"] = true.into();
        let stale = ModeSnapshot { modes: vec![], ..snap };
        assert!(exact_active_sway_output(&outputs, &stale).is_none());
    }

    #[test]
    fn w52_native_scale_journal_needs_the_same_finalized_transition() {
        let mode=OutputMode{width:3840,height:2160,mhz:59_940};
        let mut disk=DockStateMachine::with_defaults();
        disk.reconcile_hotplug(&[ExternalDisplayProbe{connector_id:"DP-1".into(),connected:true,
            mode:Some(DisplayMode::new(3840,2160,60)),hdr_active:false}]);
        disk.set_active_scaling(ScalingMode::Native);
        disk.saved_profiles.get_mut("DP-1").unwrap().audio_sink="independent-saved-route".into();
        let journal=PendingScaleSave{owner:None,disk_active_owner:None,ticket:19,source_generation:22,generation:31,mode:mode.into(),
            previous:disk.active_plan.clone(),profile:disk.saved_profiles.get("DP-1").cloned(),wanted:ScalingMode::Integer,
            disk_active_plan:None};
        disk.pending_scale_save=Some(journal.clone());
        let mut post=mode_fixture(31,Some(19),mode,ModePhase::Idle,false);
        post.modes=vec![mode];post.remaining_ms=0;
        let mut native=disk.clone();
        assert!(native.settle_scale_save(&journal,&post));
        assert_eq!(native.active_plan.scaling,ScalingMode::Integer);
        assert_eq!(native.saved_profiles["DP-1"].scaling,ScalingMode::Integer);
        assert_eq!(native.saved_profiles["DP-1"].audio_sink,"independent-saved-route");
        assert!(native.pending_scale_save.is_none());
        assert!(!native.settle_scale_save(&journal,&post)); // no replay
        for stale in [ModeSnapshot{generation:22,..post.clone()},ModeSnapshot{generation:33,..post.clone()},
            ModeSnapshot{ticket:Some(20),..post.clone()},ModeSnapshot{ticket:None,..post.clone()},
            ModeSnapshot{phase:ModePhase::Confirmed,remaining_ms:100,..post.clone()},
            ModeSnapshot{phase:ModePhase::Failed,..post.clone()}] {
            let mut snap=disk.clone();
            assert!(!snap.settle_scale_save(&journal,&stale));
            assert_eq!(snap.active_plan.scaling,ScalingMode::Native);
            assert!(snap.pending_scale_save.is_none());
        }
        let mut foreign=disk.clone();
        foreign.set_active_scaling(ScalingMode::Auto);
        assert!(!foreign.settle_scale_save(&journal,&post));
        assert_eq!(foreign.active_plan.scaling,ScalingMode::Auto);
        assert_eq!(foreign.saved_profiles["DP-1"].scaling,ScalingMode::Auto);
    }

    #[test]
    fn w52_native_scale_link_rejects_unrelated_same_value_and_replug() {
        let mode=OutputMode{width:3840,height:2160,mhz:59_940};
        let mut old=mode_fixture(22,Some(18),mode,ModePhase::Idle,false);
        old.modes=vec![mode];old.remaining_ms=0;
        let post=ModeSnapshot{generation:31,ticket:Some(19),..old.clone()};
        let original=DockReceipt::for_source(&old).with_observed_output(&observed_dock_fixture(&old, "PANEL-A"));
        let mut receipt=DockReceipt::for_source(&post).with_observed_output(&observed_dock_fixture(&post, "PANEL-A"));
        assert!(!original.same_image_scope(&receipt)); // values alone never carry intent
        receipt.owned_scale=Some((old.clone(),post.clone()));
        assert!(original.same_image_scope(&receipt));
        for next in [ModeSnapshot{generation:32,..post.clone()},ModeSnapshot{ticket:Some(20),..post.clone()}] {
            assert!(!original.same_image_scope(&receipt.clone().for_current(&next)));
        }
        assert_eq!(scale_factors(1.0,2.0,Some("nearest"),"nearest"),Ok((256,512)));
        assert!(scale_factors(1.0,2.0,None,"nearest").is_err());
        assert!(scale_factors(1.0,2.0,Some("nearest"),"linear").is_err());
        assert!(scale_factors(1.0,1.0,Some("nearest"),"nearest").is_err());
    }

    #[test]
    fn w52_dock_scale_worker_refuses_replaced_identity_and_external_scale_drift() {
        use super::super::display_ergonomics::live_output::Identity;
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let mut snap = mode_fixture(7, None, exact, ModePhase::Idle, false);
        snap.modes = vec![exact];
        let id = Identity("DP-1".into(), ["Synthetic".into(), "Dock".into(), "panel-1".into()]);
        let row = serde_json::json!({
            "name":"DP-1","make":"Synthetic","model":"Dock","serial":"panel-1","active":true,"power":true,
            "current_mode":{"width":1920,"height":1080,"refresh":59940},
            "modes":[{"width":1920,"height":1080,"refresh":59940}],
            "scale":1.0,"scale_filter":"nearest"
        });
        let read = |row: &serde_json::Value| scoped_image_output(&serde_json::json!([row]), &snap, &id);
        let reviewed = read(&row).expect("known powered external exact mode");
        let receipt = DockReceipt::for_source(&snap).with_observed_output(&serde_json::json!([&row]));
        assert_eq!(receipt.image_output_generation(&reviewed), Some(7));

        let mut changed = row.clone();
        changed["serial"] = "panel-2".into();
        assert!(read(&changed).is_none());
        changed = row.clone();
        changed["current_mode"]["refresh"] = 60_000.into();
        assert!(read(&changed).is_none());
        changed = row.clone();
        changed["scale"] = 1.25.into();
        assert!(!read(&changed).unwrap().same_image_as(&reviewed));
        changed = row.clone();
        changed["scale_filter"] = "linear".into();
        assert!(!read(&changed).unwrap().same_image_as(&reviewed));
        // Simulate a confirm-time reread with exactly the same connector,
        // EDID and mode but an off, malformed, or missing power witness.
        for power in [Some(serde_json::json!(false)), Some(serde_json::json!("true")), None] {
            changed = row.clone();
            if let Some(power) = power {
                changed["power"] = power;
            } else {
                changed.as_object_mut().unwrap().remove("power");
                assert!(exact_active_sway_output(&serde_json::json!([&changed]), &snap).is_some(),
                    "passive topology may still identify an older Sway output");
            }
            let parsed = super::super::display_ergonomics::live_output::parse(&serde_json::json!([&changed]));
            assert_eq!(receipt.image_output_generation(&parsed[0]), None);
            assert!(read(&changed).is_none());
        }
        assert!(scoped_image_output(&serde_json::json!([]), &snap, &id).is_none());

        // Verified same-filter external scale drift (DP-1 3840x2160@59.940,
        // saved Integer 2.00x/nearest, live 1.50x/nearest after replug).
        use super::super::display_ergonomics::live_output::ImageFilter;
        let uhd = OutputMode { width: 3840, height: 2160, mhz: 59_940 };
        let mut replug_snap = mode_fixture(9, None, uhd, ModePhase::Idle, false);
        replug_snap.modes = vec![uhd];
        replug_snap.remaining_ms = 0;
        let mut disk = DockStateMachine::with_defaults();
        disk.reconcile_hotplug(&[ExternalDisplayProbe {
            connector_id: "DP-1".into(),
            connected: true,
            mode: Some(DisplayMode::new(3840, 2160, 60)),
            hdr_active: false,
        }]);
        disk.set_active_scaling(ScalingMode::Integer);
        let saved_plan = disk.active_plan().clone();
        // Simulate undock before replug so on-disk active_plan is Handheld while
        // saved_profiles["DP-1"] still preserves Integer.
        let mut disk_handheld = disk.clone();
        disk_handheld.reconcile_hotplug(&[]);
        assert_eq!(disk_handheld.active_plan().mode_state, DockMode::Handheld);

        let drift_row = serde_json::json!({
            "name":"DP-1","make":"Synthetic","model":"Dock","serial":"panel-1","active":true,"power":true,
            "current_mode":{"width":3840,"height":2160,"refresh":59940},
            "modes":[{"width":3840,"height":2160,"refresh":59940}],
            "scale":1.5,"scale_filter":"nearest"
        });
        let drift_outputs = serde_json::json!([drift_row.clone()]);
        let drift = classify_observed_scale_drift(&saved_plan, &replug_snap, &drift_outputs)
            .expect("1.50x/nearest on 3840x2160@59.940 with saved Integer must classify as recoverable drift");
        assert_eq!(drift.observed_scale, 1.5);
        assert_eq!(drift.observed_filter, ImageFilter::Nearest);
        assert_eq!(drift.saved_plan, saved_plan);
        assert_eq!(
            managed_drift_scale_choices(&drift),
            vec![ScalingMode::Integer, ScalingMode::Native],
            "only same-filter choices are admissible"
        );

        // Unknown/missing filter, unrepresentable scale, unstable identity,
        // unpowered head, DSI-1, wrong mode, or already-matching 2.00x are rejected.
        for bad in [
            { let mut r = drift_row.clone(); r["scale_filter"] = serde_json::json!("cubic"); r },
            { let mut r = drift_row.clone(); r.as_object_mut().unwrap().remove("scale_filter"); r },
            { let mut r = drift_row.clone(); r["scale"] = serde_json::json!(1.333333); r },
            { let mut r = drift_row.clone(); r["scale"] = serde_json::json!(0.0); r },
            { let mut r = drift_row.clone(); r["serial"] = serde_json::json!("unknown"); r },
            { let mut r = drift_row.clone(); r["serial"] = serde_json::json!("0000"); r },
            { let mut r = drift_row.clone(); r["power"] = serde_json::json!(false); r },
            { let mut r = drift_row.clone(); r["scale"] = serde_json::json!(2.0); r },
            { let mut r = drift_row.clone(); r["current_mode"]["refresh"] = serde_json::json!(60_000); r },
        ] {
            assert!(classify_observed_scale_drift(&saved_plan, &replug_snap, &serde_json::json!([bad])).is_none());
        }
        let mut internal_plan = saved_plan.clone();
        internal_plan.connector_id = HANDHELD_CONNECTOR.into();
        internal_plan.mode_state = DockMode::Handheld;
        assert!(classify_observed_scale_drift(&internal_plan, &replug_snap, &drift_outputs).is_none());

        // Drift receipt retires immediately when guardian generation/mode/ticket changes.
        let drift_receipt = DockReceipt::for_source(&replug_snap)
            .with_observed_output(&drift_outputs).with_observed_drift(drift.clone());
        assert_eq!(drift_receipt.observed_scale_drift(), Some(&drift));
        assert!(drift_receipt.requested.is_none());
        assert!(drift_receipt.clone().for_current(&ModeSnapshot { generation: 10, ..replug_snap.clone() })
            .observed_scale_drift().is_none());
        assert!(drift_receipt.clone().for_current(&unavailable_mode_snapshot("lost"))
            .observed_scale_drift().is_none());

        // Worker validation admits explicit drift recovery (both restoring Integer 2.00x
        // and selecting same-filter Native 1.00x), and rejects stale/replaced/cross-filter/old-category clicks.
        let observed_drift_out = scoped_image_output(&drift_outputs, &replug_snap, &id).unwrap();
        let drift_edit = ScopedImageScale {owner:None,
            source: replug_snap.clone(),
            observed: observed_drift_out.clone(),
            previous: saved_plan.clone(),
            scale: ScalingMode::Integer,
            kind: ScopedScaleKind::DriftRecovery { drift: drift.clone() },
        };
        let validated_restore = validate_managed_scale_edit(
            &saved_plan, &disk_handheld, &replug_snap, &replug_snap, &drift_outputs, &drift_edit,
        ).expect("restoring saved Integer 2.00x from verified 1.50x/nearest must pass worker CAS");
        assert_eq!((validated_restore.from, validated_restore.to, validated_restore.filter), (384, 512, "nearest"));
        assert_eq!(validated_restore.wanted_scaling, ScalingMode::Integer);
        assert_eq!(validated_restore.disk_active_plan.as_ref(), Some(disk_handheld.active_plan()));
        assert!(validated_restore.resulting_drift.is_none());

        let mut native_plan = saved_plan.clone();
        native_plan.scaling = ScalingMode::Native;
        let native_edit = ScopedImageScale {owner:None,
            source: replug_snap.clone(),
            observed: observed_drift_out.clone(),
            previous: saved_plan.clone(),
            scale: ScalingMode::Native,
            kind: ScopedScaleKind::DriftRecovery { drift: drift.clone() },
        };
        let validated_native = validate_managed_scale_edit(
            &native_plan, &disk, &replug_snap, &replug_snap, &drift_outputs, &native_edit,
        ).expect("same-filter Native 1.00x from 1.50x/nearest must pass");
        assert_eq!((validated_native.from, validated_native.to, validated_native.filter), (384, 256, "nearest"));
        assert!(validated_native.disk_active_plan.is_none());

        // Settle PendingScaleSave when disk was Handheld before replug: only exact
        // finalized (post_gen, ticket) promotes saved_profiles/active_plan; failure preserves disk.
        let mut post_snap = ModeSnapshot { generation: 15, ticket: Some(7), ..replug_snap.clone() };
        post_snap.phase = ModePhase::Idle;
        post_snap.remaining_ms = 0;
        let journal = PendingScaleSave {
            owner:None, disk_active_owner:None,
            ticket: 7,
            generation: 15,
            source_generation: 9,
            mode: uhd.into(),
            previous: validated_restore.previous_plan.clone(),
            profile: disk_handheld.saved_profiles.get("DP-1").cloned(),
            wanted: validated_restore.wanted_scaling,
            disk_active_plan: validated_restore.disk_active_plan.clone(),
        };
        let mut failed_disk = disk_handheld.clone();
        failed_disk.pending_scale_save = Some(journal.clone());
        assert!(!failed_disk.settle_scale_save(&journal, &ModeSnapshot { phase: ModePhase::Reverted, ..post_snap.clone() }));
        assert_eq!(failed_disk.active_plan(), disk_handheld.active_plan());
        assert_eq!(failed_disk.saved_profiles["DP-1"].scaling, ScalingMode::Integer);
        let mut committed_disk = disk_handheld.clone();
        committed_disk.pending_scale_save = Some(journal.clone());
        assert!(committed_disk.settle_scale_save(&journal, &post_snap));
        assert_eq!(committed_disk.active_plan().connector_id, "DP-1");
        assert_eq!(committed_disk.active_plan().scaling, ScalingMode::Integer);
        assert_eq!(committed_disk.saved_profiles["DP-1"].scaling, ScalingMode::Integer);

        // Cross-filter target (Auto/Fit), old-category Confirmed edit during drift,
        // replaced serial, bumped generation, further drift, or mutated disk profile all fail.
        for cross in [ScalingMode::Auto, ScalingMode::Fit] {
            let mut bad_plan = saved_plan.clone();
            bad_plan.scaling = cross;
            assert!(validate_managed_scale_edit(
                &bad_plan, &disk, &replug_snap, &replug_snap, &drift_outputs, &drift_edit,
            ).is_err());
        }
        let stale_confirmed = ScopedImageScale {owner:None,
            source: replug_snap.clone(),
            observed: observed_drift_out.clone(),
            previous: saved_plan.clone(),
            scale: ScalingMode::Native,
            kind: ScopedScaleKind::Confirmed,
        };
        assert!(validate_managed_scale_edit(
            &native_plan, &disk, &replug_snap, &replug_snap, &drift_outputs, &stale_confirmed,
        ).is_err(), "old-category Confirmed click must remain rejected during drift");
        let mut swapped_row = drift_row.clone();
        swapped_row["serial"] = serde_json::json!("panel-2");
        assert!(validate_managed_scale_edit(
            &saved_plan, &disk, &replug_snap, &replug_snap, &serde_json::json!([swapped_row]), &drift_edit,
        ).is_err());
        assert!(validate_managed_scale_edit(
            &saved_plan, &disk, &replug_snap, &ModeSnapshot { generation: 10, ..replug_snap.clone() },
            &drift_outputs, &drift_edit,
        ).is_err());
        let mut drifted_again = drift_row.clone();
        drifted_again["scale"] = serde_json::json!(1.25);
        assert!(validate_managed_scale_edit(
            &saved_plan, &disk, &replug_snap, &replug_snap, &serde_json::json!([drifted_again]), &drift_edit,
        ).is_err());
        let mut mutated_disk = disk.clone();
        mutated_disk.set_active_scaling(ScalingMode::Native);
        assert!(validate_managed_scale_edit(
            &saved_plan, &mutated_disk, &replug_snap, &replug_snap, &drift_outputs, &drift_edit,
        ).is_err());

        // RollbackObserved restores exact observed 1.50x/nearest from applied 2.00x/nearest.
        let mut applied_row = drift_row;
        applied_row["scale"] = serde_json::json!(2.0);
        let applied_outputs = serde_json::json!([applied_row]);
        let applied_out = scoped_image_output(&applied_outputs, &post_snap, &id).unwrap();
        let rollback_edit = ScopedImageScale {owner:None,
            source: post_snap.clone(),
            observed: applied_out,
            previous: saved_plan.clone(),
            scale: ScalingMode::Integer,
            kind: ScopedScaleKind::RollbackObserved {
                target_scale: 1.5,
                target_filter: ImageFilter::Nearest,
                restore_plan: saved_plan.clone(),
            },
        };
        let validated_rb = validate_managed_scale_edit(
            &saved_plan, &committed_disk, &post_snap, &post_snap, &applied_outputs, &rollback_edit,
        ).expect("rollback to exact observed 1.50x/nearest must pass");
        assert_eq!((validated_rb.from, validated_rb.to, validated_rb.filter), (512, 384, "nearest"));
        assert_eq!(validated_rb.resulting_drift, Some(drift));
    }

    #[test]
    fn w53_drift_work_and_rollback_cannot_cross_second_output_or_replug() {
        use super::super::display_ergonomics::live_output::{Identity, ImageFilter};
        let uhd = OutputMode { width: 3840, height: 2160, mhz: 59_940 };
        let source = ModeSnapshot { modes: vec![uhd], remaining_ms: 0,
            ..mode_fixture(7, None, uhd, ModePhase::Idle, false) };
        let other = ModeSnapshot { connector:"HDMI-A-1".into(), generation:8, ..source.clone() };
        let returned = ModeSnapshot { generation:9, ..source.clone() };
        let probe = |connector: &str| ExternalDisplayProbe {
            connector_id:connector.into(), connected:true,
            mode:Some(DisplayMode::new(3840,2160,60)), hdr_active:false,
        };
        let row = |name: &str, scale: f64| serde_json::json!({
            "name":name, "make":"Synthetic", "model":"Dock", "serial":"test-panel-1",
            "active":true, "power":true, "scale":scale, "scale_filter":"nearest",
            "current_mode":{"width":3840,"height":2160,"refresh":59940},
            "modes":[{"width":3840,"height":2160,"refresh":59940}]
        });
        // Identical models/timings on both heads; the non-target comes first.
        let live = |scale| serde_json::json!([row("HDMI-A-1",1.5),row("DP-1",scale)]);
        let id = Identity("DP-1".into(), ["Synthetic".into(),"Dock".into(),"test-panel-1".into()]);
        let mut disk = DockStateMachine::with_defaults();
        disk.reconcile_hotplug(&[probe("DP-1")]);
        disk.set_active_scaling(ScalingMode::Integer);
        let saved = disk.active_plan().clone();
        let drift = classify_observed_scale_drift(&saved,&source,&live(1.5)).unwrap();
        let edit = ScopedImageScale {owner:None,
            source:source.clone(), observed:scoped_image_output(&live(1.5),&source,&id).unwrap(),
            previous:saved.clone(), scale:ScalingMode::Integer,
            kind:ScopedScaleKind::DriftRecovery{drift:drift.clone()},
        };
        let checked = validate_managed_scale_edit(&saved,&disk,&source,&source,&live(1.5),&edit).unwrap();
        assert_eq!((checked.from,checked.to), (384,512));
        // Undo belongs to its own reviewed post-apply generation as well.
        let rollback = ScopedImageScale {owner:None,
            source:source.clone(), observed:scoped_image_output(&live(2.0),&source,&id).unwrap(),
            previous:saved.clone(), scale:ScalingMode::Integer,
            kind:ScopedScaleKind::RollbackObserved{target_scale:1.5,target_filter:ImageFilter::Nearest,
                restore_plan:saved.clone()},
        };
        assert!(validate_managed_scale_edit(&saved,&disk,&source,&source,&live(2.0),&rollback).is_ok());
        let receipt = DockReceipt::for_source(&source).with_observed_output(&live(1.5)).with_observed_drift(drift);
        for next in [&other, &returned] {
            assert!(receipt.clone().for_current(next).observed_scale_drift().is_none());
            assert!(validate_managed_scale_edit(&saved,&disk,&source,next,&live(1.5),&edit).is_err());
            assert!(validate_managed_scale_edit(&saved,&disk,&source,next,&live(2.0),&rollback).is_err());
        }

        // Even a delayed final receipt for the old edit cannot overwrite the
        // new output preference after the active profile changed.
        let journal = PendingScaleSave {owner:None,disk_active_owner:None,ticket:11,generation:12,source_generation:7,mode:uhd.into(),
            previous:saved.clone(), profile:disk.saved_profiles.get("DP-1").cloned(),
            wanted:ScalingMode::Native, disk_active_plan:None};
        let post = ModeSnapshot {generation:12,ticket:Some(11),..source};
        disk.reconcile_hotplug(&[probe("HDMI-A-1")]);
        let other_plan = disk.active_plan().clone();
        let all_profiles = disk.saved_profiles.clone();
        assert_eq!(other_plan.connector_id, "HDMI-A-1");
        disk.pending_scale_save = Some(journal.clone());
        assert!(!disk.settle_scale_save(&journal,&post));
        assert_eq!(disk.active_plan(),&other_plan);
        assert_eq!(disk.saved_profiles,all_profiles);
        assert!(!disk.settle_scale_save(&journal,&post), "duplicate completion must stay retired");
    }

    #[test]
    fn w52_mode_begin_review_tracks_exact_roster_and_settled_ticket() {
        let a = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let b = OutputMode { width: 1280, height: 720, mhz: 59_940 };
        let mut reviewed = mode_fixture(7, Some(13), a, ModePhase::Confirmed, false);
        reviewed.remaining_ms = 0;
        reviewed.modes = vec![a, b];
        let reordered = ModeSnapshot { modes: vec![b, a], ..reviewed.clone() };
        assert!(same_mode_review(&reviewed, &reordered), "independent mode-roster order is irrelevant");
        for current in [
            ModeSnapshot { current: Some(b), ..reviewed.clone() },
            ModeSnapshot { ticket: Some(14), ..reviewed.clone() },
            ModeSnapshot { remaining_ms: 1, ..reviewed.clone() },
            ModeSnapshot { modes: vec![a, a], ..reviewed.clone() },
            ModeSnapshot { generation: 8, ..reviewed.clone() },
            ModeSnapshot { automatic: true, ..reviewed.clone() },
        ] {
            assert!(!same_mode_review(&reviewed, &current));
        }
    }

    #[test]
    fn w52_dock_live_roster_rejects_stale_same_timing_missing_or_changed_modes() {
        let low = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let high = OutputMode { mhz: 60_000, ..low };
        let snap = mode_fixture(7, None, low, ModePhase::Idle, false);
        let row = |m: OutputMode| serde_json::json!({"width":m.width, "height":m.height, "refresh":m.mhz});
        let active = |modes: serde_json::Value| serde_json::json!([{
            "name":"DP-1","active":true,"power":true,
            "current_mode":row(low),"modes":modes
        }]);
        // Independent enumeration order is fine; exact millihertz and every
        // advertised timing must agree before a stale list can be presented.
        assert!(exact_active_sway_output(&active(serde_json::json!([row(high),row(low)])), &snap).is_some());
        for modes in [
            serde_json::json!([row(low)]),
            serde_json::json!([row(low), row(OutputMode { mhz: 60_001, ..high })]),
            serde_json::json!([row(low), row(high), row(high)]),
            serde_json::json!([row(low), row(high), {"width":1920,"height":1080}]),
            serde_json::json!([row(low), row(OutputMode { mhz: 0, ..high })]),
            serde_json::Value::Null,
        ] {
            assert!(exact_active_sway_output(&active(modes), &snap).is_none());
        }
        assert!(exact_active_sway_output(&serde_json::json!([]), &snap).is_none());
        let replug = ModeSnapshot { generation: 8, ..snap.clone() };
        let receipt = DockReceipt { modes: vec![DisplayMode::EXTERNAL_1080P_60], ..DockReceipt::for_source(&snap) };
        assert!(receipt.for_current(&replug).modes.is_empty());
        assert!(!same_managed_mode(&snap,&replug));
    }

    #[test]
    fn w52_dock_preview_and_save_require_the_original_entire_exact_roster() {
        let low = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let high = OutputMode { mhz: 60_000, ..low };
        let extra = OutputMode { width: 1280, height: 720, mhz: 60_000 };
        let mut idle = mode_fixture(7, None, low, ModePhase::Idle, false);
        idle.modes.push(extra);
        let now = std::time::Instant::now();
        let mut txn = ModeTransaction::prepare(&idle, 7, Some(high), now).unwrap();
        txn.ticket = 11;
        let mut preview = mode_fixture(7, Some(11), high, ModePhase::Preview, false);
        preview.modes.push(extra);
        assert!(txn.may_confirm(&preview, now));
        // Original and requested timings both survive, but another option
        // was removed or changed. Do not confirm or store that old review.
        for modes in [
            vec![low, high],
            vec![low, high, OutputMode {mhz:59_940,..extra}],
            vec![low, high, extra, high],
        ] {
            let changed = ModeSnapshot { modes, ..preview.clone() };
            assert!(!txn.may_confirm(&changed, now));
        }
        txn.confirm_requested = true;
        let accepted = ModeSnapshot { phase: ModePhase::Confirmed, ..preview.clone() };
        assert!(txn.confirmed_record(&accepted, now).is_some());
        let changed = ModeSnapshot { modes: vec![low, high], ..accepted.clone() };
        assert!(txn.confirmed_record(&changed, now).is_none());
        let replug = ModeSnapshot { generation: 8, ..accepted };
        assert!(txn.confirmed_record(&replug, now).is_none());
    }

    #[test]
    fn w24_mode_preview_needs_exact_advertised_millihertz_ticket_and_generation() {
        let now = std::time::Instant::now();
        let low = OutputMode {width:1920,height:1080,mhz:59940};
        let high = OutputMode {mhz:60000,..low};
        let idle = mode_fixture(7, None, low, ModePhase::Idle, false);
        assert!(ModeTransaction::prepare(&idle, 8, Some(high), now).is_err());
        assert!(ModeTransaction::prepare(&idle, 7, Some(OutputMode{mhz:59999,..low}), now).is_err());
        let mut unsafe_output = idle.clone(); unsafe_output.connector = "DSI-1".into();
        assert!(ModeTransaction::prepare(&unsafe_output, 7, Some(high), now).is_err());
        let mut missing_original = idle.clone(); missing_original.modes = vec![high];
        assert!(ModeTransaction::prepare(&missing_original, 7, Some(high), now).is_err());
        let mut txn = ModeTransaction::prepare(&idle, 7, Some(high), now).unwrap(); txn.ticket=11;
        let preview = mode_fixture(7, Some(11), high, ModePhase::Preview, false);
        assert!(txn.may_confirm(&preview, now));
        assert!(!txn.may_confirm(&mode_fixture(8, Some(11), high, ModePhase::Preview, false), now));
        assert!(!txn.may_confirm(&mode_fixture(7, Some(12), high, ModePhase::Preview, false), now));
        assert!(!txn.may_confirm(&mode_fixture(7, Some(11), low, ModePhase::Preview, false), now));
        assert!(!txn.may_confirm(&preview, now+std::time::Duration::from_secs(15)));
        assert!(txn.confirmed_record(&preview, now).is_none());
        txn.confirm_requested=true;
        let allowed = mode_fixture(7, Some(11), high, ModePhase::Confirmed, false);
        let record=txn.confirmed_record(&allowed, now).unwrap();
        assert_eq!(record.mode.mhz,60000);
        assert!(!record.matches_current(&mode_fixture(8,Some(11),high,ModePhase::Idle,false)));
        assert!(!record.matches_current(&mode_fixture(7,Some(11),low,ModePhase::Idle,false)));
        assert!(record.matches_current(&allowed));
        let mut final_only=allowed.clone(); final_only.remaining_ms=0;
        assert!(txn.confirmed_record(&final_only,now).is_none());
        txn.cancelled=true; assert!(txn.confirmed_record(&allowed, now).is_none());
    }

    #[test]
    fn w24_mode_automatic_journal_preserves_saved_exact_choice_until_finalized() {
        let now = std::time::Instant::now();
        let low = OutputMode {width:1920,height:1080,mhz:59940};
        let high = OutputMode {mhz:60000,..low};
        let idle=mode_fixture(7,None,low,ModePhase::Idle,false);
        let mut txn=ModeTransaction::prepare(&idle,7,None,now).unwrap(); txn.ticket=9;
        assert!(txn.may_confirm(&mode_fixture(7,Some(9),high,ModePhase::Preview,true),now));
        assert!(!txn.may_confirm(&mode_fixture(7,Some(9),high,ModePhase::Preview,false),now));
        txn.confirm_requested=true;
        let candidate=txn.confirmed_record(&mode_fixture(7,Some(9),high,ModePhase::Confirmed,true),now).unwrap();
        let prior=ConfirmedOutputMode{owner:None,generation:7,connector:"DP-1".into(),mode:low.into(),automatic:false};
        let mut store=DockStateMachine::with_defaults(); store.record_confirmed_mode(prior.clone());
        let initial=store.clone();
        store.stage_mode_save(9,candidate.clone()).unwrap();
        let journal=store.pending_mode_save.clone().unwrap();
        assert_eq!(journal.previous,Some(prior.clone()));
        assert!(store.stage_mode_save(10,candidate.clone()).is_err());
        // Simulated process restart: the durable staged record retains both
        // sides; rollback drops only this candidate, not unrelated profiles.
        let serialized=serde_json::to_string(&store).unwrap();
        let mut restarted:DockStateMachine=serde_json::from_str(&serialized).unwrap();
        assert!(restarted.settle_mode_save(&journal,false)); assert_eq!(restarted,initial);
        assert!(store.settle_mode_save(&journal,true));
        assert_eq!(store.confirmed_modes.get("DP-1"),Some(&candidate));
        assert!(store.pending_mode_save.is_none());
        assert_eq!(store.handheld_plan,initial.handheld_plan);
        let mut changed:DockStateMachine=serde_json::from_str(&serialized).unwrap();
        changed.confirmed_modes.insert("DP-1".into(), prior.clone());
        assert!(!changed.settle_mode_save(&journal,false));
        assert_eq!(changed.confirmed_modes.get("DP-1"),Some(&prior));
    }

    #[test]
    fn w24_saved_exact_mode_roundtrip_and_failed_target_do_not_materialize_unconfirmed_choice() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("dock-profiles.json");
        let mode=OutputMode{width:1920,height:1080,mhz:59940};
        let mut store=DockStateMachine::with_defaults();
        store.record_confirmed_mode(ConfirmedOutputMode{owner:None,generation:8,connector:"HDMI-A-1".into(),mode:mode.into(),automatic:false});
        store.save_to_path(&path).unwrap();
        assert_eq!(DockStateMachine::read_confirmable_store(&path).unwrap(),store);
        let bad_target=dir.path().join("directory-not-file"); std::fs::create_dir(&bad_target).unwrap();
        assert!(store.save_to_path(&bad_target).is_err());
        assert_eq!(DockStateMachine::read_confirmable_store(&path).unwrap(),store);
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w24_nonmanaged_mode_api_never_writes_output() {
        let snapshot=mode_snapshot();
        assert_eq!(snapshot.phase,ModePhase::Unavailable); assert!(snapshot.modes.is_empty());
        assert!(begin_preview(&snapshot, None).is_err()); assert!(confirm_preview(1).is_err()); assert!(cancel_preview(1).is_err());
    }

    #[test]
    fn dock_mode_uses_advertised_millihertz_and_verified_scaling() {
        let mut plan=ActiveOutputPlan::default_handheld();
        plan.mode_state=DockMode::Docked{connector_id:"DP-1".into()};
        plan.connector_id="DP-1".into();
        plan.display_mode=DisplayMode::new(3840,2160,60);
        let before=serde_json::json!({"name":"DP-1","modes":[{"width":3840,"height":2160,"refresh":59940}]});
        assert_eq!(managed_scale_choices(&plan), ScalingMode::ALL);
        for mode in ScalingMode::ALL {
            plan.scaling=mode;
            let (args,rate,scale)=verify_mode_args(&plan,&before).unwrap();
            assert_eq!(rate,59940);
            assert!(args.iter().any(|v|v=="3840x2160@59.940Hz"));
            assert_eq!(scale,if mode==ScalingMode::Native {1.0} else {2.0});
            assert!(!args.iter().any(|v|matches!(v.as_str(),"DSI-1"|"dpms"|"disable"|"power")));
        }
        plan.display_mode=DisplayMode::new(1920,1200,60); // same rate, different aspect
        assert!(!managed_scale_choices(&plan).contains(&ScalingMode::Stretch));
        assert!(managed_scale_choices(&plan).contains(&ScalingMode::Fit));
        plan.scaling=ScalingMode::Stretch;
        assert!(output_scale(&plan).is_err());
        plan.scaling=ScalingMode::Fit;
        assert_eq!(output_scale(&plan).unwrap().0,1.0);
        plan.scaling=ScalingMode::Fill;
        assert!(output_scale(&plan).unwrap().0>1.0);
        assert!(verify_mode_args(&plan,&before).is_err()); // not advertised
    }

    #[test]
    fn failed_apply_and_detach_both_select_internal_without_power_commands() {
        use std::cell::Cell;
        let tries=Cell::new(0);
        let fallback=|| {tries.set(tries.get()+1); Ok(())};
        let mut d=DockStateMachine::with_defaults();
        let plan=d.reconcile_hotplug(&[ExternalDisplayProbe{connector_id:"DP-1".into(),
            connected:true,mode:Some(DisplayMode::EXTERNAL_1080P_60),hdr_active:false}]).unwrap();
        assert!(apply_route(&plan,||Ok(()),fallback).0);
        assert_eq!(tries.get(),0);
        assert!(!apply_route(&plan,||Err("mode rejected".into()),fallback).0);
        let handheld=d.reconcile_hotplug(&[]).unwrap();
        assert!(apply_route(&handheld,||panic!("not external"),fallback).0);
        assert_eq!(tries.get(),2);
        assert!(!apply_route(&handheld,||panic!("not external"),||Err("offline".into())).0);
        assert!(ipc_ack(&serde_json::json!([{"success":true}])).is_ok());
        for raw in [serde_json::json!([]),serde_json::json!([{}]),
                    serde_json::json!([{"success":true},{"success":false,"error":"unsupported"}])] {
            assert!(ipc_ack(&raw).is_err());
        }
    }

    #[test]
    fn audio_routing_uses_only_unambiguous_live_sink_ids() {
        use super::super::audio_mixer::{WpctlNodeEntry, WpctlStatusSnapshot};
        let node = |id: &str, name: &str, default| WpctlNodeEntry { id: id.into(), friendly_name: name.into(),
            volume_pct: None, muted: false, is_default: default };
        let mut snap = WpctlStatusSnapshot { sinks: vec![node("11", "Built-in Audio Analog Stereo", true),
            node("21", "HDMI", false), node("91", "USB Headphones", false)],
            sources: vec![node("31", "HDMI Source", true)], ..Default::default() };
        let mut plan = ActiveOutputPlan::default_handheld();
        assert_eq!(resolve_audio_sink(&plan, &snap), Some("11"));
        plan.mode_state = DockMode::Docked { connector_id: "DP-1".into() };
        plan.connector_id = "DP-1".into();
        plan.audio_sink = "hdmi-dp-dp-1".into();
        assert_eq!(resolve_audio_sink(&plan, &snap), Some("21"));
        snap.sinks.push(node("22", "DisplayPort", false));
        assert_eq!(resolve_audio_sink(&plan, &snap), None);
        snap.sinks[3].friendly_name = "DP-1".into();
        assert_eq!(resolve_audio_sink(&plan, &snap), Some("22"));
        plan.audio_sink = "21".into();
        assert_eq!(resolve_audio_sink(&plan, &snap), Some("21"));
        plan.audio_sink = "31".into();
        snap.sinks.clear();
        assert_eq!(resolve_audio_sink(&plan, &snap), None);
    }

    #[test]
    fn defaults_initialize_handheld_1080p_120hz_plan() {
        assert!(!ALLOW_USERLAND_DPMS_TOGGLE);
        let machine = DockStateMachine::with_defaults();
        let plan = machine.active_plan();
        assert_eq!(plan.mode_state, DockMode::Handheld);
        assert_eq!(plan.connector_id, HANDHELD_CONNECTOR);
        assert_eq!(plan.display_mode, DisplayMode::HANDHELD_1080P_120);
        assert_eq!(plan.scaling, ScalingMode::Auto);
        assert_eq!(plan.audio_sink, HANDHELD_DEFAULT_AUDIO_SINK);
        assert!(!plan.auto_hdr_preserved);
    }

    #[test]
    fn serde_round_trip_preserves_plan() {
        let machine = DockStateMachine::with_defaults();
        let json = serde_json::to_string(&machine).expect("serialize DockStateMachine");
        let decoded: DockStateMachine =
            serde_json::from_str(&json).expect("deserialize DockStateMachine");
        assert_eq!(decoded, machine);
    }

    #[test]
    fn handheld_to_docked_and_back_preserves_saved_profile_and_auto_hdr() {
        let mut machine = DockStateMachine::with_defaults();
        let dp_probe = vec![ExternalDisplayProbe {
            connector_id: "DP-1".into(),
            connected: true,
            mode: Some(DisplayMode::new(2560, 1440, 120)),
            hdr_active: true,
        }];

        let docked = machine
            .reconcile_hotplug(&dp_probe)
            .expect("should transition to Docked");
        assert_eq!(
            docked.mode_state,
            DockMode::Docked {
                connector_id: "DP-1".into()
            }
        );
        assert_eq!(docked.display_mode, DisplayMode::new(2560, 1440, 120));
        assert!(docked.auto_hdr_preserved);

        // Customize scaling & PipeWire sink ID while docked.
        machine.set_active_scaling(ScalingMode::Integer);
        machine.set_preferred_audio_sink("52");
        assert_eq!(
            build_wpctl_set_default_cmd(&machine.active_plan().audio_sink),
            Some(vec!["set-default".into(), "52".into()])
        );

        // Sway command never touches DPMS or DSI-1.
        let sway_cmd = build_sway_output_mode_cmd(machine.active_plan()).expect("sway cmd");
        assert!(!sway_cmd.iter().any(|a| a.eq_ignore_ascii_case("dpms")));
        assert!(!sway_cmd.iter().any(|a| a == HANDHELD_CONNECTOR));
        assert!(sway_cmd.iter().any(|a| a == "2560x1440@120Hz"));

        // Disconnect DP-1 -> returns cleanly to Handheld (DSI-1) without latching external Auto-HDR.
        let returned = machine
            .reconcile_hotplug(&[])
            .expect("should return to Handheld");
        assert_eq!(returned.mode_state, DockMode::Handheld);
        assert_eq!(returned.connector_id, HANDHELD_CONNECTOR);
        assert!(!returned.auto_hdr_preserved);
        assert!(build_sway_output_mode_cmd(machine.active_plan()).is_none());

        // Reconnect DP-1 -> restores saved Integer scaling, audio sink "52", and per-connector Auto-HDR.
        let redocked = machine
            .reconcile_hotplug(&dp_probe)
            .expect("should re-dock");
        assert_eq!(redocked.scaling, ScalingMode::Integer);
        assert_eq!(redocked.audio_sink, "52");
        assert!(redocked.auto_hdr_preserved);
    }

    #[test]
    fn external_hdr_is_scoped_per_connector_across_undock_and_redock() {
        let mut machine = DockStateMachine::with_defaults();

        // Dock on HDR DP-1.
        let docked_hdr = machine
            .reconcile_hotplug(&[ExternalDisplayProbe {
                connector_id: "DP-1".into(),
                connected: true,
                mode: Some(DisplayMode::new(3840, 2160, 60)),
                hdr_active: true,
            }])
            .expect("dock on HDR DP-1");
        assert!(docked_hdr.auto_hdr_preserved);

        // Undock to handheld SDR panel (DSI-1) -> Auto-HDR must not latch onto handheld.
        let handheld = machine.reconcile_hotplug(&[]).expect("undock to handheld");
        assert_eq!(handheld.mode_state, DockMode::Handheld);
        assert_eq!(handheld.connector_id, HANDHELD_CONNECTOR);
        assert!(!handheld.auto_hdr_preserved);

        // Dock on a different SDR monitor (HDMI-A-1) -> stays SDR.
        let other_sdr = machine
            .reconcile_hotplug(&[ExternalDisplayProbe {
                connector_id: "HDMI-A-1".into(),
                connected: true,
                mode: Some(DisplayMode::new(1920, 1080, 60)),
                hdr_active: false,
            }])
            .expect("dock on SDR HDMI-A-1");
        assert_eq!(
            other_sdr.mode_state,
            DockMode::Docked {
                connector_id: "HDMI-A-1".into()
            }
        );
        assert!(!other_sdr.auto_hdr_preserved);

        // Undock and re-dock on DP-1 (even if probe transiently reports hdr_active: false)
        // -> DP-1's saved per-connector auto_hdr_preserved flag is restored.
        let _ = machine.reconcile_hotplug(&[]).expect("undock from HDMI-A-1");
        let redocked_dp = machine
            .reconcile_hotplug(&[ExternalDisplayProbe {
                connector_id: "DP-1".into(),
                connected: true,
                mode: Some(DisplayMode::new(3840, 2160, 60)),
                hdr_active: false,
            }])
            .expect("re-dock on DP-1");
        assert!(redocked_dp.auto_hdr_preserved);
    }

    #[test]
    fn direct_external_to_external_swap_isolates_hdr_per_connector() {
        let mut machine = DockStateMachine::with_defaults();

        // Dock directly on HDR DP-1.
        let docked_dp = machine
            .reconcile_hotplug(&[ExternalDisplayProbe {
                connector_id: "DP-1".into(),
                connected: true,
                mode: Some(DisplayMode::new(3840, 2160, 60)),
                hdr_active: true,
            }])
            .expect("dock on HDR DP-1");
        assert_eq!(
            docked_dp.mode_state,
            DockMode::Docked {
                connector_id: "DP-1".into()
            }
        );
        assert!(docked_dp.auto_hdr_preserved);

        // Direct external-to-external swap to SDR HDMI-A-1 (no intermediate empty undock)
        // -> HDMI-A-1 must not inherit DP-1's auto_hdr_preserved flag.
        let swapped_hdmi = machine
            .reconcile_hotplug(&[ExternalDisplayProbe {
                connector_id: "HDMI-A-1".into(),
                connected: true,
                mode: Some(DisplayMode::new(1920, 1080, 60)),
                hdr_active: false,
            }])
            .expect("direct swap to SDR HDMI-A-1");
        assert_eq!(
            swapped_hdmi.mode_state,
            DockMode::Docked {
                connector_id: "HDMI-A-1".into()
            }
        );
        assert!(!swapped_hdmi.auto_hdr_preserved);

        // Direct swap back to DP-1 with hdr_active: false -> DP-1's saved auto_hdr_preserved
        // flag is restored cleanly.
        let swapped_back_dp = machine
            .reconcile_hotplug(&[ExternalDisplayProbe {
                connector_id: "DP-1".into(),
                connected: true,
                mode: Some(DisplayMode::new(3840, 2160, 60)),
                hdr_active: false,
            }])
            .expect("direct swap back to DP-1");
        assert_eq!(
            swapped_back_dp.mode_state,
            DockMode::Docked {
                connector_id: "DP-1".into()
            }
        );
        assert!(swapped_back_dp.auto_hdr_preserved);
    }

    #[test]
    fn drm_and_sway_parsers_ignore_internal_dsi_panel() {
        assert_eq!(parse_drm_connector_name("card0-DP-1").as_deref(), Some("DP-1"));
        assert_eq!(
            parse_drm_connector_name("card1-HDMI-A-1").as_deref(),
            Some("HDMI-A-1")
        );
        assert_eq!(parse_drm_connector_name("card0-DSI-1"), None);
        assert_eq!(parse_drm_connector_name("card0-eDP-1"), None);
        assert!(parse_drm_status("connected\n"));
        assert!(!parse_drm_status("disconnected\n"));

        let sway_json = r#"[
            {"name": "DSI-1", "active": true, "current_mode": {"width": 1920, "height": 1080, "refresh": 120000}},
            {"name": "DP-1", "active": true, "hdr": false, "current_mode": {"width": 3840, "height": 2160, "refresh": 60000}}
        ]"#;
        let probes = parse_sway_get_outputs_external(sway_json);
        assert_eq!(probes.len(), 1);
        assert_eq!(probes[0].connector_id, "DP-1");
        assert_eq!(probes[0].mode, Some(DisplayMode::new(3840, 2160, 60)));
    }

    #[test]
    fn atomic_disk_round_trip_persists_dock_profiles() {
        let dir = std::env::temp_dir().join(format!(
            "aurora_dock_profile_test_{}",
            std::process::id()
        ));
        let path = dir.join(DOCK_PROFILES_FILENAME);
        let mut machine = DockStateMachine::with_defaults();
        let _ = machine.reconcile_hotplug(&[ExternalDisplayProbe {
            connector_id: "HDMI-A-1".into(),
            connected: true,
            mode: Some(DisplayMode::new(1920, 1080, 60)),
            hdr_active: false,
        }]);
        machine.set_active_scaling(ScalingMode::Fit);
        machine.save_to_path(&path).expect("save dock-profiles.json");
        let loaded = DockStateMachine::load_from_path(&path);
        assert_eq!(loaded, machine);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w53_multi_external_hotplug_preserves_active_connector_across_order_jitter() {
        let mut machine = DockStateMachine::with_defaults();
        let dp = ExternalDisplayProbe {
            connector_id: "DP-1".into(),
            connected: true,
            mode: Some(DisplayMode::new(2560, 1440, 120)),
            hdr_active: true,
        };
        let hdmi = ExternalDisplayProbe {
            connector_id: "HDMI-A-1".into(),
            connected: true,
            mode: Some(DisplayMode::new(1920, 1080, 60)),
            hdr_active: false,
        };

        let docked = machine.reconcile_hotplug(&[dp.clone()]).expect("dock on DP-1");
        assert_eq!(docked.connector_id, "DP-1");
        machine.set_active_scaling(ScalingMode::Fit);
        machine.set_preferred_audio_sink("52");

        // Second external screen appears ahead of DP-1 in DRM/Sway enumeration order.
        assert!(machine.reconcile_hotplug(&[hdmi.clone(), dp.clone()]).is_none());
        assert_eq!(
            machine.active_plan().mode_state,
            DockMode::Docked { connector_id: "DP-1".into() }
        );
        assert_eq!(machine.active_plan().connector_id, "DP-1");
        assert_eq!(machine.active_plan().display_mode, DisplayMode::new(2560, 1440, 120));
        assert_eq!(machine.active_plan().scaling, ScalingMode::Fit);
        assert_eq!(machine.active_plan().audio_sink, "52");
        assert!(machine.active_plan().auto_hdr_preserved);

        // Order flips again -> stays pinned to DP-1 without spurious plan change.
        assert!(machine.reconcile_hotplug(&[dp, hdmi]).is_none());
        assert_eq!(machine.active_plan().connector_id, "DP-1");
    }

    #[test]
    fn w53_observed_multi_external_pins_active_connector_and_falls_back_cleanly() {
        use serde_json::json;
        let mut dock = DockStateMachine::with_defaults();
        let hdmi = json!({
            "name": "HDMI-A-1", "active": true, "power": true, "hdr": true,
            "current_mode": {"width": 1920, "height": 1080, "refresh": 59940},
            "modes": [
                {"width": 1920, "height": 1080, "refresh": 59940},
                {"width": 3840, "height": 2160, "refresh": 60000}
            ]
        });
        let dp = json!({
            "name": "DP-1", "active": true, "power": true,
            "current_mode": {"width": 2560, "height": 1440, "refresh": 120000},
            "modes": [{"width": 2560, "height": 1440, "refresh": 120000}]
        });
        let panel = json!({
            "name": "DSI-1", "active": true, "power": true,
            "current_mode": {"width": 1080, "height": 1920, "refresh": 59940},
            "modes": [{"width": 1080, "height": 1920, "refresh": 59940}]
        });
        let probes_of = |outputs: &serde_json::Value| {
            parse_sway_get_outputs_external(&outputs.to_string())
        };

        // Dock on HDMI-A-1 first with a saved 4K preference + custom scaling/audio.
        let initial_outputs = json!([hdmi, panel]);
        dock.reconcile_hotplug(&probes_of(&initial_outputs));
        dock.set_active_scaling(ScalingMode::Fit);
        dock.set_preferred_audio_sink("52");
        dock.saved_profiles
            .get_mut("HDMI-A-1")
            .expect("saved HDMI-A-1 profile")
            .display_mode = DisplayMode::new(3840, 2160, 60);
        let saved = dock.saved_profiles.clone();
        let handheld = dock.handheld_plan.clone();

        // Second external display DP-1 appears ahead of HDMI-A-1 (BTreeMap order).
        // Read-only observation must stay pinned to HDMI-A-1 with its live Sway mode
        // (1080p@60, not the saved 4K preference) and must not mutate saved_profiles.
        let both_outputs = json!([dp, hdmi, panel]);
        let both_probes = probes_of(&both_outputs);
        assert_eq!(
            both_probes.iter().map(|p| p.connector_id.as_str()).collect::<Vec<_>>(),
            vec!["DP-1", "HDMI-A-1"]
        );
        show_observed_dock_plan(&mut dock, &both_probes, Some(&both_outputs));
        assert_eq!(
            dock.active_plan.mode_state,
            DockMode::Docked { connector_id: "HDMI-A-1".into() }
        );
        assert_eq!(dock.active_plan.connector_id, "HDMI-A-1");
        assert_eq!(dock.active_plan.display_mode, DisplayMode::new(1920, 1080, 60));
        assert_eq!(dock.active_plan.scaling, ScalingMode::Fit);
        assert_eq!(dock.active_plan.audio_sink, "52");
        assert!(dock.active_plan.auto_hdr_preserved);
        assert_eq!(dock.saved_profiles, saved);

        // When HDMI-A-1 becomes inactive, unpowered, stale-mode, ambiguous, or
        // disconnected while DP-1 remains live, fall back to DP-1 without mutating saved_profiles.
        let mut hdmi_inactive = hdmi.clone();
        hdmi_inactive["active"] = false.into();
        let mut hdmi_unpowered = hdmi.clone();
        hdmi_unpowered["power"] = false.into();
        let mut hdmi_stale = hdmi.clone();
        hdmi_stale["modes"] = json!([{"width": 1920, "height": 1080, "refresh": 60000}]);
        let mut hdmi_disconnected_probes = both_probes.clone();
        hdmi_disconnected_probes[1].connected = false;

        for (outputs, probes) in [
            (json!([dp, hdmi_inactive, panel]), &both_probes),
            (json!([dp, hdmi_unpowered, panel]), &both_probes),
            (json!([dp, hdmi_stale, panel]), &both_probes),
            (json!([dp, hdmi, {"name": "HDMI-A-1", "active": false}, panel]), &both_probes),
            (json!([dp, panel]), &both_probes),
            (both_outputs.clone(), &hdmi_disconnected_probes),
        ] {
            let mut probe_dock = dock.clone();
            show_observed_dock_plan(&mut probe_dock, probes, Some(&outputs));
            assert_eq!(
                probe_dock.active_plan.mode_state,
                DockMode::Docked { connector_id: "DP-1".into() }
            );
            assert_eq!(probe_dock.active_plan.connector_id, "DP-1");
            assert_eq!(
                probe_dock.active_plan.display_mode,
                DisplayMode::new(2560, 1440, 120)
            );
            assert_eq!(probe_dock.saved_profiles, saved);
        }

        // When both external outputs are inactive/unpowered, fall back to Handheld (DSI-1)
        // with the observed native panel rate and untouched saved_profiles/handheld_plan.
        let mut dp_inactive = dp.clone();
        dp_inactive["active"] = false.into();
        let mut dp_unpowered = dp.clone();
        dp_unpowered["power"] = false.into();
        for outputs in [
            json!([dp_inactive, hdmi_inactive, panel]),
            json!([dp_unpowered, hdmi_unpowered, panel]),
        ] {
            let mut probe_dock = dock.clone();
            show_observed_dock_plan(&mut probe_dock, &both_probes, Some(&outputs));
            assert_eq!(probe_dock.active_plan.mode_state, DockMode::Handheld);
            assert_eq!(probe_dock.active_plan.connector_id, HANDHELD_CONNECTOR);
            assert_eq!(probe_dock.active_plan.display_mode.refresh_hz, 60);
            assert_eq!(probe_dock.handheld_plan, handheld);
            assert_eq!(probe_dock.saved_profiles, saved);
        }
    }

    #[test]
    fn w53_external_loss_switch_preserves_dirty_active_plan_and_updates_surviving_mode() {
        let mut machine = DockStateMachine::with_defaults();
        let dp = ExternalDisplayProbe {
            connector_id: "DP-1".into(),
            connected: true,
            mode: Some(DisplayMode::new(2560, 1440, 120)),
            hdr_active: false,
        };
        let _ = machine.reconcile_hotplug(&[dp]).expect("dock on DP-1");

        // Pre-seed surviving HDMI-A-1 with an invalid saved mode to verify repair on switch-in.
        machine.saved_profiles.insert(
            "HDMI-A-1".into(),
            SavedDisplayProfile {
                connector_id: "HDMI-A-1".into(),
                display_mode: DisplayMode::new(0, 0, 0),
                scaling: ScalingMode::Integer,
                audio_sink: "hdmi-dp-hdmi-a-1".into(),
                auto_hdr_preserved: false,
            },
        );

        // Mutate active_plan directly (simulating runtime edits not yet flushed to saved_profiles).
        machine.active_plan.display_mode = DisplayMode::new(3840, 2160, 60);
        machine.active_plan.scaling = ScalingMode::Fill;
        machine.active_plan.audio_sink = "64".into();
        machine.active_plan.auto_hdr_preserved = true;

        // DP-1 disconnects while HDMI-A-1 remains connected.
        let switched = machine
            .reconcile_hotplug(&[
                ExternalDisplayProbe {
                    connector_id: "DP-1".into(),
                    connected: false,
                    mode: None,
                    hdr_active: false,
                },
                ExternalDisplayProbe {
                    connector_id: "HDMI-A-1".into(),
                    connected: true,
                    mode: Some(DisplayMode::new(1920, 1080, 60)),
                    hdr_active: false,
                },
            ])
            .expect("switch to surviving HDMI-A-1");
        assert_eq!(
            switched.mode_state,
            DockMode::Docked { connector_id: "HDMI-A-1".into() }
        );
        assert_eq!(switched.display_mode, DisplayMode::new(1920, 1080, 60));
        assert_eq!(switched.scaling, ScalingMode::Integer);
        assert!(!switched.auto_hdr_preserved);

        // Lost DP-1 dirty runtime configuration must be saved back before switching away.
        let saved_dp = machine.saved_profiles.get("DP-1").expect("saved DP-1 profile");
        assert_eq!(saved_dp.display_mode, DisplayMode::new(3840, 2160, 60));
        assert_eq!(saved_dp.scaling, ScalingMode::Fill);
        assert_eq!(saved_dp.audio_sink, "64");
        assert!(saved_dp.auto_hdr_preserved);

        // Reconnecting DP-1 alone restores all dirty fields cleanly.
        let restored = machine
            .reconcile_hotplug(&[ExternalDisplayProbe {
                connector_id: "DP-1".into(),
                connected: true,
                mode: Some(DisplayMode::new(1920, 1080, 60)),
                hdr_active: false,
            }])
            .expect("restore DP-1");
        assert_eq!(restored.display_mode, DisplayMode::new(3840, 2160, 60));
        assert_eq!(restored.scaling, ScalingMode::Fill);
        assert_eq!(restored.audio_sink, "64");
        assert!(restored.auto_hdr_preserved);
    }

    #[test]
    fn w53_stale_numeric_audio_sink_resolves_deterministically_across_generic_external_sinks() {
        use super::super::audio_mixer::{WpctlNodeEntry, WpctlStatusSnapshot};
        let node = |id: &str, name: &str, default| WpctlNodeEntry {
            id: id.into(),
            friendly_name: name.into(),
            volume_pct: None,
            muted: false,
            is_default: default,
        };

        let mut plan = ActiveOutputPlan::default_handheld();
        plan.mode_state = DockMode::Docked { connector_id: "HDMI-A-1".into() };
        plan.connector_id = "HDMI-A-1".into();
        plan.audio_sink = "52".into(); // stale numeric PipeWire node ID

        // Generic PipeWire names without literal connector tokens ("hdmi-a-1"):
        // deterministic lowest-ID selection regardless of enumeration order.
        let snap_a = WpctlStatusSnapshot {
            sinks: vec![
                node("11", "Built-in Audio Analog Stereo", true),
                node("91", "USB Headphones", false),
                node("42", "HDMI / DisplayPort 2 Stereo", false),
                node("41", "HDMI / DisplayPort Stereo", false),
            ],
            ..Default::default()
        };
        assert_eq!(resolve_audio_sink(&plan, &snap_a), Some("41"));

        let snap_b = WpctlStatusSnapshot {
            sinks: vec![
                node("11", "Built-in Audio Analog Stereo", true),
                node("41", "HDMI / DisplayPort Stereo", false),
                node("42", "HDMI / DisplayPort 2 Stereo", false),
                node("91", "USB Headphones", false),
            ],
            ..Default::default()
        };
        assert_eq!(resolve_audio_sink(&plan, &snap_b), Some("41"));

        // Transport-family match beats a stale default from the other external transport.
        let snap_family = WpctlStatusSnapshot {
            sinks: vec![
                node("11", "Built-in Audio Analog Stereo", false),
                node("41", "DisplayPort Stereo", true),
                node("42", "HDMI Stereo", false),
            ],
            ..Default::default()
        };
        assert_eq!(resolve_audio_sink(&plan, &snap_family), Some("42"));
        plan.mode_state = DockMode::Docked { connector_id: "DP-1".into() };
        plan.connector_id = "DP-1".into();
        assert_eq!(resolve_audio_sink(&plan, &snap_family), Some("41"));

        // Never misroute to wrong-mode sinks when no matching mode candidates exist.
        let internal_only = WpctlStatusSnapshot {
            sinks: vec![
                node("11", "Built-in Audio Analog Stereo", true),
                node("91", "USB Headphones", false),
            ],
            ..Default::default()
        };
        assert_eq!(resolve_audio_sink(&plan, &internal_only), None);

        let mut handheld = ActiveOutputPlan::default_handheld();
        handheld.audio_sink = "52".into();
        let external_only = WpctlStatusSnapshot {
            sinks: vec![
                node("41", "HDMI / DisplayPort Stereo", true),
                node("42", "DisplayPort Stereo", false),
            ],
            ..Default::default()
        };
        assert_eq!(resolve_audio_sink(&handheld, &external_only), None);
    }

    #[test]
    fn m48b_repro_same_named_replacement_cannot_publish_prior_preference_as_observed() {
        let exact = OutputMode { width: 2560, height: 1440, mhz: 59_940 };
        let make = |generation: u64| ModeSnapshot {
            generation, connector:"DP-1".into(), current: Some(exact),
            modes: vec![exact], automatic:false, ticket:None, phase:ModePhase::Idle,
            remaining_ms:0, detail:String::new(),
        };
        let mut a = observed_dock_fixture(&make(7), "SYNTH-A");
        a[0]["hdr"] = true.into();
        let b = observed_dock_fixture(&make(9), "SYNTH-B");
        let parse = |outs: &serde_json::Value| parse_sway_get_outputs_external(&outs.to_string());
        let mut dock = DockStateMachine::with_defaults();
        assert!(dock.select_owned_profile(&parse(&a)[0], &"a".repeat(64), DisplayMode::new(2560,1440,60)));
        dock.set_active_scaling(ScalingMode::Fit);
        dock.set_preferred_audio_sink("synthetic-A-audio");
        let preferences = dock.saved_profiles.clone();
        let panel = serde_json::json!([{"name":"DSI-1","active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":59940},
            "modes":[{"width":1080,"height":1920,"refresh":59940}]}]);
        show_unowned_dock_plan(&mut dock, &parse(&panel), Some(&panel));
        assert_eq!(dock.active_plan.connector_id, HANDHELD_CONNECTOR);
        assert_eq!(dock.active_plan.display_mode.refresh_hz, 60);
        assert_eq!(dock.saved_profiles, preferences);

        show_unowned_dock_plan(&mut dock, &parse(&b), Some(&b));
        assert_eq!(dock.active_plan.connector_id, "DP-1");
        assert_eq!(dock.active_plan.display_mode, DisplayMode::new(2560,1440,60));
        assert_eq!(dock.saved_profiles, preferences, "replacement must not erase the first display profile");
        assert_eq!(
            (dock.active_plan.scaling, dock.active_plan.audio_sink.as_str(), dock.active_plan.auto_hdr_preserved),
            (ScalingMode::Auto, "hdmi-dp-dp-1", false),
            "different EDID serial borrowed old display preferences",
        );
        // Once owner B is positively proven, only its own fresh plan is
        // selected; switching back to A recovers all of A's fields.
        assert!(dock.select_owned_profile(&parse(&b)[0], &"b".repeat(64), DisplayMode::new(2560,1440,60)));
        assert_eq!(dock.active_plan.scaling, ScalingMode::Auto);
        dock.set_active_scaling(ScalingMode::Integer);
        dock.set_preferred_audio_sink("synthetic-B-audio");
        assert!(dock.select_owned_profile(&parse(&a)[0], &"a".repeat(64), DisplayMode::new(2560,1440,60)));
        assert_eq!((dock.active_plan.scaling,dock.active_plan.audio_sink.as_str(),dock.active_plan.auto_hdr_preserved),
            (ScalingMode::Fit,"synthetic-A-audio",true));
        assert!(dock.select_owned_profile(&parse(&b)[0], &"b".repeat(64), DisplayMode::new(2560,1440,60)));
        assert_eq!((dock.active_plan.scaling,dock.active_plan.audio_sink.as_str(),dock.active_plan.auto_hdr_preserved),
            (ScalingMode::Integer,"synthetic-B-audio",false));
    }

    #[test]
    fn m48b_repro_fresh_guardian_receipt_cannot_authorize_an_old_connector_profile() {
        let exact = OutputMode { width: 2560, height: 1440, mhz: 59_940 };
        let source = ModeSnapshot { generation: 42, connector:"DP-1".into(),
            current:Some(exact), modes:vec![exact], automatic:false, ticket:None,
            phase:ModePhase::Idle, remaining_ms:0, detail:String::new() };
        let a = observed_dock_fixture(&source, "SYNTH-A");
        let next = ModeSnapshot { generation:44, ..source.clone() };
        let mut b = observed_dock_fixture(&next, "SYNTH-B");
        b[0]["scale"] = serde_json::json!(1.25);
        b[0]["scale_filter"] = "linear".into();
        let parse = |outs: &serde_json::Value| parse_sway_get_outputs_external(&outs.to_string());

        let mut identity = DockOutputIdentity::new();
        let mut receipt_a = DockReceipt::for_source(&source).with_observed_output(&a);
        identity.retain(&mut receipt_a);
        assert!(receipt_a.output_identity.is_some());
        identity.observe_departure(&source, Some(&serde_json::json!([{"name":"DSI-1","active":true}])));
        let mut late = DockReceipt::for_source(&source).with_observed_output(&a);
        identity.retain(&mut late);
        assert!(late.output_identity.is_none(), "guardian generation fencing itself still works");
        assert!(exact_active_sway_output(&b,&next).is_some());
        let mut receipt_b = DockReceipt::for_source(&next).with_observed_output(&b);
        identity.retain(&mut receipt_b);
        assert!(receipt_b.output_identity.is_some());
        assert_ne!(receipt_a.output_identity, receipt_b.output_identity);

        let mut dock = DockStateMachine::with_defaults();
        assert!(dock.select_owned_profile(&parse(&a)[0], &"a".repeat(64), observed_legacy_mode(exact).unwrap()));
        dock.set_active_scaling(ScalingMode::Fit);
        dock.select_owned_handheld();
        let disk = dock.clone();
        // Exact same profile selection, observed mode and drift classification
        // invoked by ARM64 refresh once fresh B has a separate valid receipt.
        assert!(dock.select_owned_profile(&parse(&b)[0], &"b".repeat(64), observed_legacy_mode(exact).unwrap()));
        dock.active_plan.display_mode = observed_legacy_mode(exact).unwrap();
        let drift = owned_profile_drift(&dock,&disk,&next,&b);
        assert!(drift.is_none(), "new physical witness reauthorizes a stale connector-keyed Fit profile: {drift:?}");
    }


    #[test]
    fn m48b_owned_scale_journal_cannot_cross_same_connector_and_legacy_profiles_stay_unclaimed() {
        let mode = OutputMode { width: 2560, height: 1440, mhz: 59_940 };
        let probe = ExternalDisplayProbe {connector_id:"DP-1".into(),connected:true,
            mode:Some(observed_legacy_mode(mode).unwrap()),hdr_active:false};
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let mut disk = DockStateMachine::with_defaults();
        disk.reconcile_hotplug(std::slice::from_ref(&probe));
        disk.set_active_scaling(ScalingMode::Fit);
        let legacy = disk.saved_profiles["DP-1"].clone();
        assert!(disk.select_owned_profile(&probe,&a,probe.mode.unwrap()));
        assert_eq!(disk.active_plan.scaling,ScalingMode::Auto);
        disk.set_active_scaling(ScalingMode::Integer);
        let journal=PendingScaleSave {ticket:19,generation:31,source_generation:22,mode:mode.into(),
            previous:disk.active_plan.clone(),profile:disk.saved_profiles.get(&profile_key("DP-1",Some(&a))).cloned(),
            wanted:ScalingMode::Fit,disk_active_plan:None,owner:Some(a.clone()),disk_active_owner:Some(a.clone())};
        disk.pending_scale_save=Some(journal.clone());
        let mut snap=mode_fixture(31,Some(19),mode,ModePhase::Idle,false);
        snap.modes=vec![mode];snap.remaining_ms=0;
        let mut original=disk.clone();
        assert!(original.settle_scale_save(&journal,&snap));
        assert_eq!(original.active_plan.scaling,ScalingMode::Fit);
        assert!(disk.select_owned_profile(&probe,&b,probe.mode.unwrap()));
        let profiles=disk.saved_profiles.clone();
        assert!(!disk.settle_scale_save(&journal,&snap));
        assert_eq!(disk.saved_profiles,profiles);
        assert_eq!(disk.active_plan.scaling,ScalingMode::Auto);
        assert_eq!(disk.saved_profiles["DP-1"],legacy);
        let typed: DockStateMachine=serde_json::from_str(&serde_json::to_string(&disk).unwrap()).unwrap();
        assert_eq!(typed,disk);
    }


    #[test]
    fn m50p_dock_return_keeps_preference_book_through_ambiguous_reordered_observations() {
        use serde_json::json;
        let exact = OutputMode { width: 1920, height: 1080, mhz: 59_940 };
        let mut source = mode_fixture(7, None, exact, ModePhase::Idle, false);
        source.remaining_ms = 0;
        let mut original = observed_dock_fixture(&source, "SYNTH-A");
        original[0]["hdr"] = true.into();
        let mut sibling = observed_dock_fixture(&source, "SYNTH-B")[0].clone();
        sibling["name"] = "HDMI-A-1".into();
        let panel = json!({"name":"DSI-1","active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":59940},
            "modes":[{"width":1080,"height":1920,"refresh":59940}]});
        let parse = |rows: &serde_json::Value| parse_sway_get_outputs_external(&rows.to_string());
        let mut dock = DockStateMachine::with_defaults();
        dock.set_active_scaling(ScalingMode::Native);
        dock.set_preferred_audio_sink("synthetic-panel");
        let handheld = dock.handheld_plan.clone();
        // A stale connector-only record must never be adopted by unknown B.
        dock.reconcile_hotplug(&parse(&original));
        dock.set_active_scaling(ScalingMode::Stretch);
        dock.set_preferred_audio_sink("old-connector-only");
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let observed = observed_legacy_mode(exact).unwrap();
        assert!(dock.select_owned_profile(&parse(&original)[0], &a, observed));
        dock.set_active_scaling(ScalingMode::Fit);
        dock.set_preferred_audio_sink("synthetic-A");
        let preferences = dock.saved_profiles.clone();
        let mut fence = DockOutputIdentity::new();

        for reversed in [false, true] {
            let mut rows = vec![original[0].clone(), sibling.clone(), panel.clone()];
            if reversed { rows.reverse(); }
            let rows = json!(rows);
            assert_eq!(dock_scope_after_poll(&mut fence, &source, Some(&rows)), Some(7));
            show_unowned_dock_plan(&mut dock, &parse(&rows), Some(&rows));
            assert_eq!(dock.active_plan.connector_id, "DP-1"); // pin previous live route
            assert_eq!(dock.active_plan.scaling, ScalingMode::Auto);
            assert_eq!(dock.active_profile_owner(), None);
            assert_eq!(dock.saved_profiles, preferences);
            assert_eq!(dock.handheld_plan, handheld);
            assert!(dock.select_owned_profile(&parse(&rows).into_iter().find(|p| p.connector_id=="DP-1").unwrap(), &a, observed));
            assert_eq!((dock.active_plan.scaling,dock.active_plan.audio_sink.as_str()), (ScalingMode::Fit,"synthetic-A"));
        }
        let mut missing = original[0].clone();
        missing.as_object_mut().unwrap().remove("serial");
        let missing = json!([missing, panel]);
        assert_eq!(dock_scope_after_poll(&mut fence, &source, Some(&missing)), None);
        show_unowned_dock_plan(&mut dock, &parse(&missing), Some(&missing));
        assert_eq!(dock.active_plan.connector_id, "DP-1");
        assert_eq!(dock.active_plan.audio_sink, "hdmi-dp-dp-1");
        assert_eq!(dock.active_profile_owner(), None);
        assert_eq!(dock.saved_profiles, preferences);

        // An inactive twin with same connector makes DP ambiguous. The
        // alternate live display may be shown neutrally, not gain A's profile.
        let mut twin = original[0].clone();
        twin["active"] = false.into(); twin["serial"] = "SYNTH-B".into();
        let ambiguous = json!([original[0], twin, sibling, panel]);
        assert_eq!(dock_scope_after_poll(&mut fence, &source, Some(&ambiguous)), None);
        assert!(parse(&ambiguous).iter().all(|row| row.connector_id != "DP-1"));
        show_unowned_dock_plan(&mut dock, &parse(&ambiguous), Some(&ambiguous));
        assert_eq!(dock.active_plan.connector_id, "HDMI-A-1");
        assert_eq!((dock.active_plan.scaling,dock.active_plan.audio_sink.as_str()), (ScalingMode::Auto,"hdmi-dp-hdmi-a-1"));
        assert_eq!(dock.saved_profiles, preferences);
        let detached = json!([panel]);
        assert_eq!(dock_scope_after_poll(&mut fence, &source, Some(&detached)), None);
        show_unowned_dock_plan(&mut dock, &parse(&detached), Some(&detached));
        assert_eq!(dock.active_plan.connector_id, HANDHELD_CONNECTOR);
        assert_eq!(dock.active_plan.display_mode.refresh_hz, 60);
        assert_eq!(dock.active_plan.scaling, handheld.scaling);
        assert_eq!(dock.active_plan.audio_sink, handheld.audio_sink);
        assert_eq!(dock.handheld_plan, handheld); // readback did not persist 60Hz as default
        assert_eq!(dock.saved_profiles, preferences);

        // A late identical sample after positive departure cannot revive
        // the old generation. Fresh guardian generation selects A only.
        assert_eq!(dock_scope_after_poll(&mut fence, &source, Some(&original)), None);
        let fresh = ModeSnapshot { generation: 8, ..source.clone() };
        assert_eq!(dock_scope_after_poll(&mut fence, &fresh, Some(&original)), Some(8));
        assert!(dock.select_owned_profile(&parse(&original)[0], &a, observed));
        assert_eq!((dock.active_plan.scaling,dock.active_plan.audio_sink.as_str(),dock.active_plan.auto_hdr_preserved),
            (ScalingMode::Fit,"synthetic-A",true));
        let mut replaced = observed_dock_fixture(&fresh, "SYNTH-B");
        replaced[0]["hdr"] = false.into();
        assert_eq!(dock_scope_after_poll(&mut fence, &fresh, Some(&replaced)), None);
        let next = ModeSnapshot { generation: 9, ..fresh };
        assert_eq!(dock_scope_after_poll(&mut fence, &next, Some(&replaced)), Some(9));
        assert!(dock.select_owned_profile(&parse(&replaced)[0], &b, observed));
        assert_eq!((dock.active_plan.scaling,dock.active_plan.audio_sink.as_str(),dock.active_plan.auto_hdr_preserved),
            (ScalingMode::Auto,"hdmi-dp-dp-1",false));
        assert_eq!(dock.saved_profiles.get(&profile_key("DP-1",Some(&a))),preferences.get(&profile_key("DP-1",Some(&a))));
        assert_eq!(dock.handheld_plan,handheld);
        assert!(!ALLOW_USERLAND_DPMS_TOGGLE);
    }
}
