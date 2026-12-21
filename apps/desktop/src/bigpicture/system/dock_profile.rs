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
        }
    }

    pub(crate) fn active_plan(&self) -> &ActiveOutputPlan {
        &self.active_plan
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

    /// Load a persisted [`DockStateMachine`] from `path`, falling back to defaults on error.
    pub(crate) fn load_from_path(path: &Path) -> Self {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Self::with_defaults();
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_DOCK_PROFILE_BYTES {
            return Self::with_defaults();
        }
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::with_defaults();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_else(|_| Self::with_defaults())
    }

    /// Load a persisted [`DockStateMachine`] from [`Self::default_store_path`].
    pub(crate) fn load_from_disk() -> Self {
        Self::default_store_path()
            .map(|p| Self::load_from_path(&p))
            .unwrap_or_else(Self::with_defaults)
    }

    /// Atomically persist the dock profiles to `path` (rejecting symlink targets).
    pub(crate) fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to write dock-profiles.json through a symlink",
            ));
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, format!("{json}\n"))?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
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
        let connected = probes
            .iter()
            .find(|p| p.connected && is_external_connector_name(&p.connector_id));

        match connected {
            Some(ext) => {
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
                if let Some(m) = ext.mode.filter(|m| m.is_valid())
                    && !profile.display_mode.is_valid()
                {
                    profile.display_mode = m;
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
                    connector_id.clone(),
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
                    connector_id.clone(),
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
    for out in outputs {
        let Some(name) = out.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if !is_external_connector_name(name) {
            continue;
        }
        let connected = out
            .get("active")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let mode = out.get("current_mode").and_then(|cm| {
            let w = u32::try_from(cm.get("width")?.as_u64()?).ok()?;
            let h = u32::try_from(cm.get("height")?.as_u64()?).ok()?;
            let mhz = u32::try_from(cm.get("refresh")?.as_u64()?).ok()?;
            let hz = if mhz > 1000 { mhz.saturating_add(500) / 1000 } else { mhz };
            let m = DisplayMode::new(w, h, hz);
            m.is_valid().then_some(m)
        });
        let hdr_active = out
            .get("hdr")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        probes.push(ExternalDisplayProbe {
            connector_id: name.to_owned(),
            connected,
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
    let docked = matches!(&plan.mode_state, DockMode::Docked { .. });
    let candidates: Vec<_> = nodes.into_iter().filter(|n| {
        let name = n.friendly_name.to_lowercase();
        let dp = name.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| word == "dp");
        let external = name.contains("hdmi") || name.contains("displayport") || name.contains("display port") || dp;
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
    }
    // Do not arbitrarily route to the first of several different displays.
    let default = candidates.iter().find(|n| n.is_default);
    default.map(|n| n.id.as_str()).or_else(|| match candidates.as_slice() {
        [only] => Some(only.id.as_str()), _ => None,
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
    // Called only on our blocking workers. Cancellation kills the subprocess,
    // not just its waiter, so a wedged compositor cannot hold the controller.
    let rt = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
    let mut cmd = tokio::process::Command::new(tool);
    cmd.args(args).env("LC_ALL","C").kill_on_drop(true);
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
fn sway_outputs() -> Result<serde_json::Value,String> {
    let v: serde_json::Value = serde_json::from_str(&command_output("swaymsg",&["-r","-t","get_outputs"])?)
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

#[cfg(target_os="linux")]
#[derive(Clone,Default)]
pub(crate) struct DockReceipt {
    pub requested: Option<ActiveOutputPlan>,
    pub modes: Vec<DisplayMode>,
    pub detail: String,
}
#[cfg(target_os="linux")]
static RECEIPT: std::sync::Mutex<Option<DockReceipt>> = std::sync::Mutex::new(None);
#[cfg(target_os="linux")]
pub(crate) fn dock_receipt() -> DockReceipt {
    RECEIPT.lock().unwrap_or_else(|e|e.into_inner()).clone().unwrap_or_default()
}

#[cfg(target_os="linux")]
pub(crate) enum DockEdit { Scale(String,ScalingMode), Mode(String,DisplayMode) }

#[cfg(target_os="linux")]
static EDITS: std::sync::Mutex<Vec<DockEdit>> = std::sync::Mutex::new(Vec::new());

#[cfg(target_os="linux")]
pub(crate) fn enqueue_dock_edit(edit: DockEdit) {
    let mut edits=EDITS.lock().unwrap_or_else(|e|e.into_inner());
    // Preserve the latest click per connector and setting, before handing it to a worker.
    // Multiple workers may start out of order; never let an older edit win the race.
    edits.retain(|old| !match (old,&edit) {
        (DockEdit::Scale(a,_),DockEdit::Scale(b,_)) | (DockEdit::Mode(a,_),DockEdit::Mode(b,_)) => a==b,
        _ => false,
    });
    edits.push(edit);
}

#[cfg(target_os="linux")]
pub(crate) fn live_dock_session() -> bool {
    std::env::var("AURORA_ODIN_SESSION").as_deref()==Ok("1")
        && std::env::var_os("SWAYSOCK").is_some_and(|s| !s.is_empty())
        && std::env::var("AURORA_SWAY_PID").ok().and_then(|s| s.parse::<u32>().ok()).is_some_and(|p|p>1)
        && ["AURORA_WAYLAND_PROBE","AURORA_MENU_PROBE","AURORA_ISOLATED_PROBE"].iter().all(|k|std::env::var_os(k).is_none())
}

/// One writer serializes Settings, the background hotplug poll and user edits.
/// Only a kernel/compositor-observed connection or an explicit edit can apply.
#[cfg(target_os="linux")]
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

    #[test]
    fn dock_mode_uses_advertised_millihertz_and_verified_scaling() {
        let mut plan=ActiveOutputPlan::default_handheld();
        plan.mode_state=DockMode::Docked{connector_id:"DP-1".into()};
        plan.connector_id="DP-1".into();
        plan.display_mode=DisplayMode::new(3840,2160,60);
        let before=serde_json::json!({"name":"DP-1","modes":[{"width":3840,"height":2160,"refresh":59940}]});
        for mode in ScalingMode::ALL {
            plan.scaling=mode;
            let (args,rate,scale)=verify_mode_args(&plan,&before).unwrap();
            assert_eq!(rate,59940);
            assert!(args.iter().any(|v|v=="3840x2160@59.940Hz"));
            assert_eq!(scale,if mode==ScalingMode::Native {1.0} else {2.0});
            assert!(!args.iter().any(|v|matches!(v.as_str(),"DSI-1"|"dpms"|"disable"|"power")));
        }
        plan.display_mode=DisplayMode::new(1920,1200,60);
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
}
