//! Standalone KWin Wayland Game Mode launcher, window-rule / placeholder
//! deferral policy, safe one-shot rollback guard, and direct-scanout A/B
//! telemetry parity with `odin_sway`.
//!
//! Launches Aurora fullscreen on Odin 3 `DSI-1` (`1080x1920@120Hz`, rotated 90°
//! clockwise -> `1920x1080` logical landscape) directly under `kwin_wayland --drm`
//! without Gamescope or Plasma desktop shell processes.

use crate::bigpicture::quick_access::chord_bridge::{MENU_CONTROLLER_ENV, menu_controller_env};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use std::process::ExitStatus;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use std::time::Duration;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use tokio::process::{Child, Command};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use tokio::signal::unix::{SignalKind, signal};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use tokio::time::timeout;

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const DEFAULT_KWIN_BIN: &str = "/usr/bin/kwin_wayland";
const DEFAULT_SOCKET_NAME: &str = "aurora-kwin-0";
const LAUNCHER_APP_ID: &str = "SteamInRust";
const PANEL_CONNECTOR: &str = "DSI-1";
const VIRTUAL_CONNECTOR: &str = "Virtual-0";
const PANEL_PHYS_WIDTH: u32 = 1080;
const PANEL_PHYS_HEIGHT: u32 = 1920;
const LOGICAL_WIDTH: u32 = 1920;
const LOGICAL_HEIGHT: u32 = 1080;
const MAX_UNIX_SOCKET_PATH_BYTES: usize = 107;
const PROBE_ENV: &str = "AURORA_ISOLATED_PROBE";
const ROLLBACK_SCHEMA: &str = "aurora-kwin-rollback-v1";
const TELEMETRY_SCHEMA: &str = "odin3-scanout-ab-v1";

/// KMS `rotation` property bitmask values from Linux DRM UAPI (`drm_blend.h`).
pub(crate) const DRM_MODE_ROTATE_0: u64 = 0x1;
pub(crate) const DRM_MODE_ROTATE_90: u64 = 0x2;
pub(crate) const DRM_MODE_ROTATE_270: u64 = 0x8;

/// CLI entrypoint for standalone KWin Game Mode, planning, telemetry, and rollback.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn entrypoint() -> Option<Result<()>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.first()?.to_str()? {
        "--odin-kwin" => Some((|| {
            let settings = KwinSettings::read(&args[1..])?;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(supervise(settings))
        })()),
        "--odin-kwin-plan" => Some(report_plan(&args[1..])),
        "--odin-kwin-telemetry" => Some(report_telemetry(&args[1..])),
        "--odin-kwin-rollback" => Some(run_rollback_cli(&args[1..])),
        _ => None,
    }
}

/// Physical portrait (`1080x1920`) to landscape (`1920x1080`) panel orientation.
///
/// Convention mapping across Odin 3 stacks:
/// - `Clockwise90` (default): Sway `transform 90` == KWin `"Rotated270"` ==
///   Wayland `WL_OUTPUT_TRANSFORM_270` (3) == DRM `DRM_MODE_ROTATE_270` (`0x8`).
/// - `Clockwise270` (`--reverse`): Sway `transform 270` == KWin `"Rotated90"` ==
///   Wayland `WL_OUTPUT_TRANSFORM_90` (1) == DRM `DRM_MODE_ROTATE_90` (`0x2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PanelTransform {
    Clockwise90,
    Clockwise270,
}

impl PanelTransform {
    pub(crate) fn sway_degrees(self) -> u16 {
        match self {
            Self::Clockwise90 => 90,
            Self::Clockwise270 => 270,
        }
    }

    pub(crate) fn kwin_name(self) -> &'static str {
        match self {
            Self::Clockwise90 => "Rotated270",
            Self::Clockwise270 => "Rotated90",
        }
    }

    pub(crate) fn drm_rotation_mask(self) -> u64 {
        match self {
            Self::Clockwise90 => DRM_MODE_ROTATE_270,
            Self::Clockwise270 => DRM_MODE_ROTATE_90,
        }
    }

    #[cfg(test)]
    pub(crate) fn wayland_transform(self) -> u32 {
        match self {
            Self::Clockwise90 => 3,
            Self::Clockwise270 => 1,
        }
    }

    pub(crate) fn logical_size(self) -> (u32, u32) {
        match self {
            Self::Clockwise90 | Self::Clockwise270 => (LOGICAL_WIDTH, LOGICAL_HEIGHT),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KwinSettings {
    pub headless: bool,
    pub transform: PanelTransform,
    pub hz: u16,
    pub hdr: bool,
    pub vrr: bool,
    pub color_pipeline: bool,
    pub direct_scanout: bool,
    pub allow_tearing: bool,
    pub defer_placeholder: bool,
    pub menu_controller: bool,
    pub socket_name: String,
}

impl KwinSettings {
    pub(crate) fn parse(args: &[impl AsRef<OsStr>]) -> Result<Self> {
        let mut iter = args.iter().map(|s| s.as_ref().to_str());
        let headless = match iter.next() {
            Some(Some("--virtual")) => true,
            Some(Some("--drm")) => false,
            _ => return Err("expected --virtual or --drm".into()),
        };
        let mut s = Self {
            headless,
            transform: PanelTransform::Clockwise90,
            hz: 120,
            hdr: false,
            vrr: false,
            color_pipeline: false,
            direct_scanout: true,
            allow_tearing: false,
            defer_placeholder: true,
            menu_controller: !headless,
            socket_name: DEFAULT_SOCKET_NAME.to_owned(),
        };
        while let Some(arg) = iter.next() {
            match arg {
                Some("--60hz") => s.hz = 60,
                Some("--120hz") => s.hz = 120,
                Some("--reverse") => s.transform = PanelTransform::Clockwise270,
                Some("--hdr") => s.hdr = true,
                Some("--vrr") => s.vrr = true,
                Some("--color-pipeline") => s.color_pipeline = true,
                Some("--no-direct-scanout") => s.direct_scanout = false,
                Some("--allow-tearing") => s.allow_tearing = true,
                Some("--no-defer-placeholder") => s.defer_placeholder = false,
                Some("--defer-placeholder") => s.defer_placeholder = true,
                Some("--no-menu-controller") => s.menu_controller = false,
                Some("--menu-controller") => s.menu_controller = !s.headless,
                Some("--socket") => {
                    let Some(Some(name)) = iter.next() else {
                        return Err("missing value for --socket".into());
                    };
                    if !is_safe_socket_name(name) {
                        return Err("invalid Wayland socket name".into());
                    }
                    s.socket_name = name.to_owned();
                }
                _ => return Err("unknown or conflicting KWin option".into()),
            }
        }
        Ok(s)
    }

    pub(crate) fn output_name(&self) -> &'static str {
        if self.headless {
            VIRTUAL_CONNECTOR
        } else {
            PANEL_CONNECTOR
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn read(args: &[impl AsRef<OsStr>]) -> Result<Self> {
        Self::read_with_env(args, |k| env::var_os(k), is_virtual_sandbox_isolated)
    }

    pub(crate) fn read_with_env(
        args: &[impl AsRef<OsStr>],
        get_env: impl Fn(&str) -> Option<OsString>,
        check_virtual_sandbox: impl FnOnce() -> Result<bool>,
    ) -> Result<Self> {
        let mut settings = Self::parse(args)?;
        const GRAPHICAL_SESSION_VARS: [&str; 6] = [
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "DISPLAY",
            "GAMESCOPE_WAYLAND_DISPLAY",
            "SWAYSOCK",
            "I3SOCK",
        ];
        if GRAPHICAL_SESSION_VARS
            .iter()
            .any(|name| get_env(name).is_some_and(|v| !v.is_empty()))
        {
            return Err("refusing to replace or nest in an existing graphical session".into());
        }
        if settings.headless {
            if get_env(PROBE_ENV).as_deref() != Some(OsStr::new("1")) || !check_virtual_sandbox()? {
                return Err("use a render-node-only sandbox for --virtual".into());
            }
            settings.menu_controller = false;
        } else if get_env(PROBE_ENV).is_some()
            || get_env("XDG_SESSION_ID").is_none_or(|v| v.is_empty())
        {
            return Err("a dedicated login session is required for --drm".into());
        } else if menu_controller_env(false, get_env(MENU_CONTROLLER_ENV).as_deref()).is_none() {
            settings.menu_controller = false;
        }
        Ok(settings)
    }

    pub(crate) fn plan_json(&self) -> Value {
        let (lw, lh) = self.transform.logical_size();
        json!({
            "scope": "plan",
            "compositor": "kwin",
            "backend": if self.headless { "virtual" } else { "drm" },
            "output": self.output_name(),
            "mode": [PANEL_PHYS_WIDTH, PANEL_PHYS_HEIGHT],
            "logical": [lw, lh],
            "hz": self.hz,
            "sway_transform": self.transform.sway_degrees(),
            "kwin_transform": self.transform.kwin_name(),
            "drm_rotation_mask": self.transform.drm_rotation_mask(),
            "hdr_requested": self.hdr,
            "vrr_requested": self.vrr,
            "color_pipeline": self.color_pipeline,
            "direct_scanout_requested": self.direct_scanout,
            "allow_tearing": self.allow_tearing,
            "placeholder_deferral": self.defer_placeholder,
            "menu_controller": self.menu_controller && !self.headless,
            "socket": self.socket_name,
            "gamescope": false,
            "plasma_shell": false,
            "physical": Value::Null,
        })
    }
}

pub(crate) fn is_safe_socket_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.contains("..")
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn is_virtual_sandbox_isolated() -> Result<bool> {
    if Path::new("/dev/input").exists() || Path::new("/run/dbus/system_bus_socket").exists() {
        return Ok(false);
    }
    let has_card = fs::read_dir("/dev/dri")?.try_fold(false, |found, e| {
        Ok::<_, io::Error>(found || e?.file_name().as_encoded_bytes().starts_with(b"card"))
    })?;
    Ok(!has_card)
}

/// Complete, auditable specification for invoking standalone `kwin_wayland`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KwinCommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_set: BTreeMap<String, OsString>,
    pub env_remove: Vec<String>,
}

/// Keep the compositor off this implicit layer without changing the game's
/// pre-session policy. Preserve an outer shell's marker, including raw bytes.
fn set_kwin_shell_graphics(
    env_set: &mut BTreeMap<String, OsString>,
    inherited_marker: Option<OsString>,
    inherited_disable: Option<&OsStr>,
) {
    let game_marker = inherited_marker.unwrap_or_else(|| match inherited_disable {
        None => OsString::from("unset"),
        Some(value) => {
            let mut saved = OsString::from("set:");
            saved.push(value);
            saved
        }
    });
    env_set.insert("AURORA_ODIN_GAME_LSFG".into(), game_marker);
    env_set.insert("DISABLE_LSFG_SGSR".into(), "1".into());
}

/// Build the standalone `kwin_wayland` command without Gamescope or Plasma shell.
pub(crate) fn build_kwin_command(
    settings: &KwinSettings,
    kwin_bin: &Path,
    isolated_config_dir: &Path,
    runtime_dir: &Path,
    previous_xdg_config: Option<&str>,
    exit_with_session: Option<&str>,
) -> Result<KwinCommandSpec> {
    if !is_safe_socket_name(&settings.socket_name) {
        return Err("invalid Wayland socket name".into());
    }
    let full_socket = runtime_dir.join(&settings.socket_name);
    if full_socket.to_string_lossy().len() > MAX_UNIX_SOCKET_PATH_BYTES {
        return Err("KWin Wayland socket path exceeds Unix sockaddr_un limit".into());
    }
    let mut args = Vec::new();
    if settings.headless {
        args.extend([
            "--virtual".to_owned(),
            "--width".to_owned(),
            PANEL_PHYS_WIDTH.to_string(),
            "--height".to_owned(),
            PANEL_PHYS_HEIGHT.to_string(),
        ]);
    } else {
        args.push("--drm".to_owned());
        args.push("--xwayland".to_owned());
    }
    // Strip Plasma lockscreen, desktop global shortcuts, and KActivities bloat.
    args.extend([
        "--no-lockscreen".to_owned(),
        "--no-global-shortcuts".to_owned(),
        "--no-kactivities".to_owned(),
        "--socket".to_owned(),
        settings.socket_name.clone(),
    ]);
    if let Some(session_cmd) = exit_with_session {
        if session_cmd.is_empty()
            || session_cmd.contains(char::is_whitespace)
            || session_cmd.contains('\0')
        {
            return Err("exit-with-session launcher path must not contain whitespace".into());
        }
        args.push("--exit-with-session".to_owned());
        args.push(session_cmd.to_owned());
    }

    let mut env_set = BTreeMap::new();
    env_set.insert("XDG_SESSION_TYPE".to_owned(), "wayland".into());
    env_set.insert("XDG_CURRENT_DESKTOP".to_owned(), "kwin-aurora".into());
    env_set.insert("QT_QPA_PLATFORM".to_owned(), "wayland".into());
    set_kwin_shell_graphics(
        &mut env_set,
        std::env::var_os("AURORA_ODIN_GAME_LSFG"),
        std::env::var_os("DISABLE_LSFG_SGSR").as_deref(),
    );
    env_set.insert("DISABLE_GAMESCOPE_WSI".to_owned(), "1".into());
    env_set.insert("AURORA_COMPOSITOR".to_owned(), "kwin".into());
    env_set.insert(
        "AURORA_WAYLAND_SESSION".to_owned(),
        if settings.headless { "probe" } else { "drm" }.into(),
    );
    env_set.insert(
        "XDG_CONFIG_HOME".to_owned(),
        isolated_config_dir.as_os_str().to_owned(),
    );
    env_set.insert(
        "AURORA_PREVIOUS_CONFIG".to_owned(),
        previous_xdg_config.unwrap_or("").into(),
    );
    if settings.headless {
        env_set.insert(
            "KWIN_RENDER_NODES".to_owned(),
            "/dev/dri/renderD128".into(),
        );
    }
    if settings.color_pipeline {
        env_set.insert("KWIN_DRM_USE_COLOR_PIPELINE".to_owned(), "1".into());
    }
    if !settings.direct_scanout {
        env_set.insert("KWIN_DRM_NO_DIRECT_SCANOUT".to_owned(), "1".into());
    }
    let enable_menu_controller = !settings.headless && settings.menu_controller;
    if enable_menu_controller {
        env_set.insert(MENU_CONTROLLER_ENV.to_owned(), "1".into());
    }

    let mut env_remove = vec![
        "ENABLE_GAMESCOPE_WSI".to_owned(),
        "GAMESCOPE_WAYLAND_DISPLAY".to_owned(),
        "SWAYSOCK".to_owned(),
        "I3SOCK".to_owned(),
        "WLR_ODIN_SCANOUT_ROTATION".to_owned(),
        "WLR_ODIN_TRACE_FLIPS".to_owned(),
        "LD_LIBRARY_PATH".to_owned(),
        "LD_PRELOAD".to_owned(),
        "KWIN_DRM_DEVICES".to_owned(),
        "PLASMA_USE_QT_SCALING".to_owned(),
    ];
    if !enable_menu_controller {
        env_remove.push(MENU_CONTROLLER_ENV.to_owned());
    }
    if !settings.headless {
        env_remove.push("KWIN_RENDER_NODES".to_owned());
    }
    if settings.direct_scanout {
        env_remove.push("KWIN_DRM_NO_DIRECT_SCANOUT".to_owned());
    }
    if !settings.color_pipeline {
        env_remove.push("KWIN_DRM_USE_COLOR_PIPELINE".to_owned());
    }

    Ok(KwinCommandSpec {
        program: kwin_bin.to_path_buf(),
        args,
        env_set,
        env_remove,
    })
}

/// Output timing and display policy for Odin 3 `DSI-1` or `Virtual-0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OutputConfig {
    pub headless: bool,
    pub width: u32,
    pub height: u32,
    pub hz: u16,
    pub native_mhz: Option<u32>,
    pub transform: PanelTransform,
    pub hdr: bool,
    pub vrr: bool,
    pub allow_tearing: bool,
    pub brightness: Option<f64>,
}

impl OutputConfig {
    pub(crate) fn from_settings(
        settings: &KwinSettings,
        native_mhz: Option<u32>,
        brightness: Option<f64>,
    ) -> Result<Self> {
        if !matches!(settings.hz, 60 | 120) {
            return Err("unsupported Odin 3 panel refresh rate".into());
        }
        if let Some(mhz) = native_mhz {
            let expected = i64::from(settings.hz) * 1000;
            if (i64::from(mhz) - expected).abs() >= 500 {
                return Err("native panel millihertz disagrees with requested Hz".into());
            }
        }
        if let Some(b) = brightness {
            if !b.is_finite() || b <= 0.0 || b > 1.0 {
                return Err("invalid panel brightness".into());
            }
        }
        Ok(Self {
            headless: settings.headless,
            width: PANEL_PHYS_WIDTH,
            height: PANEL_PHYS_HEIGHT,
            hz: settings.hz,
            native_mhz,
            transform: settings.transform,
            hdr: settings.hdr,
            vrr: settings.vrr,
            allow_tearing: settings.allow_tearing,
            brightness,
        })
    }

    pub(crate) fn refresh_mhz(&self) -> u32 {
        self.native_mhz.unwrap_or_else(|| u32::from(self.hz) * 1000)
    }

    pub(crate) fn connector_name(&self) -> &'static str {
        if self.headless {
            VIRTUAL_CONNECTOR
        } else {
            PANEL_CONNECTOR
        }
    }

    /// Generate a standalone KWin 6.8 `kwinoutputconfig.json` document.
    pub(crate) fn to_kwin_output_json(&self) -> Value {
        let mode = if self.headless {
            // KWin 6.8 ships a 60 Hz Preferred virtual mode; Generated | Custom (10)
            // installs a 120 Hz mode so VirtualOutput::applyChanges updates its timer.
            json!({
                "basic": {
                    "width": self.width,
                    "height": self.height,
                    "refreshRate": self.refresh_mhz(),
                },
                "flags": if self.hz == 120 { 10 } else { 1 },
            })
        } else {
            json!({
                "width": self.width,
                "height": self.height,
                "refreshRate": self.refresh_mhz(),
            })
        };

        let mut output = serde_json::Map::new();
        output.insert("connectorName".into(), json!(self.connector_name()));
        output.insert("autoRotation".into(), json!("Never"));
        output.insert("scale".into(), json!(1.0));
        output.insert("transform".into(), json!(self.transform.kwin_name()));
        output.insert("mode".into(), mode.clone());
        output.insert(
            "vrrPolicy".into(),
            json!(if self.vrr { "Automatic" } else { "Never" }),
        );
        output.insert("highDynamicRange".into(), json!(self.hdr));
        output.insert("wideColorGamut".into(), json!(self.hdr));
        output.insert("allowTearing".into(), json!(self.allow_tearing));
        if self.headless && self.hz != 60 {
            output.insert("customModes".into(), json!([mode]));
        }
        if let Some(brightness) = self.brightness {
            output.insert("brightness".into(), json!(brightness));
        }

        let layout = json!({
            "enabled": true,
            "outputIndex": 0,
            "position": { "x": 0, "y": 0 },
            "priority": 0,
            "replicationSource": "",
        });

        json!([
            { "name": "outputs", "data": [Value::Object(output)] },
            { "name": "setups", "data": [{ "lidClosed": false, "outputs": [layout] }] },
        ])
    }

    /// Adapt an existing KWin `kwinoutputconfig.json` (including KWin 6.8 `cvt`
    /// DRM timing entries) into an isolated game-mode config without ever
    /// modifying the source file.
    pub(crate) fn adapt_existing_kwin_output_json(&self, existing: &Value) -> Result<Value> {
        if self.headless {
            return Ok(self.to_kwin_output_json());
        }
        let mut cloned = existing.clone();
        let groups = cloned
            .as_array_mut()
            .ok_or("kwinoutputconfig.json must be a JSON array")?;
        let outputs_group = groups
            .iter_mut()
            .find(|g| g["name"] == "outputs")
            .ok_or("missing outputs group in kwinoutputconfig.json")?;
        let outputs = outputs_group["data"]
            .as_array_mut()
            .ok_or("missing outputs data array")?;
        let mut dsi_matches: Vec<&mut Value> = outputs
            .iter_mut()
            .filter(|o| o["connectorName"] == PANEL_CONNECTOR)
            .collect();
        if dsi_matches.len() != 1 {
            return Err("expected exactly one DSI-1 entry in kwinoutputconfig.json".into());
        }
        let selected = dsi_matches.remove(0);

        // Validate physical panel geometry (handles both legacy/basic and KWin 6.8 cvt blocks).
        let saved_mode = selected
            .get("mode")
            .ok_or("DSI-1 entry missing mode")?;
        if let Some(cvt) = saved_mode.get("cvt") {
            let hdisp = cvt["hdisplay"].as_u64();
            let vdisp = cvt["vdisplay"].as_u64();
            let clock = cvt["clock"].as_u64().unwrap_or(0);
            if hdisp != Some(u64::from(PANEL_PHYS_WIDTH))
                || vdisp != Some(u64::from(PANEL_PHYS_HEIGHT))
                || clock == 0
            {
                return Err("unsupported KWin DRM cvt timing for DSI-1".into());
            }
        } else {
            let basic = saved_mode.get("basic").unwrap_or(saved_mode);
            if basic["width"].as_u64() != Some(u64::from(PANEL_PHYS_WIDTH))
                || basic["height"].as_u64() != Some(u64::from(PANEL_PHYS_HEIGHT))
            {
                return Err("unexpected DSI-1 physical dimensions".into());
            }
        }

        let obj = selected
            .as_object_mut()
            .ok_or("DSI-1 entry must be an object")?;
        obj.insert("scale".into(), json!(1.0));
        obj.insert("autoRotation".into(), json!("Never"));
        obj.insert("transform".into(), json!(self.transform.kwin_name()));
        obj.insert(
            "mode".into(),
            json!({
                "width": self.width,
                "height": self.height,
                "refreshRate": self.refresh_mhz(),
            }),
        );
        obj.insert(
            "vrrPolicy".into(),
            json!(if self.vrr { "Automatic" } else { "Never" }),
        );
        obj.insert("highDynamicRange".into(), json!(self.hdr));
        obj.insert("wideColorGamut".into(), json!(self.hdr));
        obj.insert("allowTearing".into(), json!(self.allow_tearing));
        if let Some(brightness) = self.brightness {
            obj.insert("brightness".into(), json!(brightness));
        }
        Ok(cloned)
    }
}

/// Minimal KWin compositor config (`kwinrc`) and window rules (`kwinrulesrc`)
/// tailored for fullscreen Game Mode, direct scanout, and placeholder deferral.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KwinRulesConfig {
    pub allow_tearing: bool,
    pub defer_placeholder: bool,
    pub instant_animations: bool,
}

impl KwinRulesConfig {
    pub(crate) fn from_settings(settings: &KwinSettings) -> Self {
        Self {
            allow_tearing: settings.allow_tearing,
            defer_placeholder: settings.defer_placeholder,
            instant_animations: true,
        }
    }

    /// Generate `kwinrc` disabling desktop shell effects that block direct scanout.
    pub(crate) fn render_kwinrc(&self) -> String {
        let anim_factor = if self.instant_animations { "0" } else { "1" };
        let tearing = if self.allow_tearing { "true" } else { "false" };
        let desktops = if self.defer_placeholder { 2 } else { 1 };
        format!(
            "[Compositing]\n\
             AllowTearing={tearing}\n\
             AnimationDurationFactor={anim_factor}\n\
             GLCore=true\n\
             LatencyPolicy=Low\n\
             WindowsBlockCompositing=false\n\
             \n\
             [Desktops]\n\
             Number={desktops}\n\
             Rows=1\n\
             \n\
             [Plugins]\n\
             blurEnabled=false\n\
             contrastEnabled=false\n\
             fadeEnabled=false\n\
             kscreenEnabled=false\n\
             overviewEnabled=false\n\
             presentwindowsEnabled=false\n\
             screenedgeEnabled=false\n\
             slideEnabled=false\n\
             slidingpopupsEnabled=false\n\
             translucencyEnabled=false\n\
             wobblywindowsEnabled=false\n\
             \n\
             [Wayland]\n\
             VirtualKeyboardEnabled=false\n\
             \n\
             [Windows]\n\
             AutoRaise=false\n\
             FocusPolicy=ClickToFocus\n\
             FocusStealingPreventionLevel=0\n\
             Placement=Maximizing\n"
        )
    }

    /// Generate `kwinrulesrc` providing fullscreen, borderless, console-suppression,
    /// and launcher placeholder deferral parity with `odin_sway`.
    ///
    /// Notice Aurora (`SteamInRust`) uses `fullscreenrule=3` (Apply Initially)
    /// rather than `2` (Force), so games launched from Aurora can cleanly take
    /// fullscreen without the launcher stealing it back.
    pub(crate) fn render_kwinrulesrc(&self) -> String {
        let mut rules = vec![
            (
                "aurora-launcher",
                format!(
                    "Description=Aurora Game Mode Launcher\n\
                     wmclass={LAUNCHER_APP_ID}\n\
                     wmclasscomplete=false\n\
                     wmclassmatch=1\n\
                     noborder=true\n\
                     noborderrule=2\n\
                     fullscreen=true\n\
                     fullscreenrule=3\n\
                     skiptaskbar=true\n\
                     skiptaskbarrule=2\n\
                     skippager=true\n\
                     skippagerrule=2\n"
                ),
            ),
            (
                "aurora-console-defer",
                "Description=Defer Wine/Proton Console Helpers\n\
                 wmclass=conhost.exe|wineconsole.exe\n\
                 wmclasscomplete=false\n\
                 wmclassmatch=3\n\
                 acceptfocus=false\n\
                 acceptfocusrule=2\n\
                 fullscreen=false\n\
                 fullscreenrule=2\n\
                 minimize=true\n\
                 minimizerule=3\n\
                 skiptaskbar=true\n\
                 skiptaskbarrule=2\n\
                 skippager=true\n\
                 skippagerrule=2\n\
                 skipswitcher=true\n\
                 skipswitcherrule=2\n"
                    .to_owned(),
            ),
        ];

        if self.defer_placeholder {
            rules.push((
                "aurora-placeholder-defer",
                format!(
                    "Description=Aurora Placeholder Deferral Layering\n\
                     wmclass={LAUNCHER_APP_ID}\n\
                     wmclasscomplete=false\n\
                     wmclassmatch=1\n\
                     above=false\n\
                     aboverule=2\n\
                     fsplevel=1\n\
                     fsplevelrule=2\n"
                ),
            ));
        }

        let ids: Vec<&str> = rules.iter().map(|(id, _)| *id).collect();
        let mut out = format!("[General]\ncount={}\nrules={}\n", rules.len(), ids.join(","));
        for (id, body) in rules {
            out.push('\n');
            out.push('[');
            out.push_str(id);
            out.push_str("]\n");
            out.push_str(&body);
        }
        out
    }
}

/// Safe one-shot rollback record stored strictly inside private runtime storage.
///
/// Because standalone KWin never mutates system display-manager files or the
/// user's Plasma `~/.config/kwin*` files, removing this volatile runtime state
/// on exit (or automatic kernel tmpfs reset on reboot) guarantees return to the
/// user's normal session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RollbackRecord {
    pub schema: String,
    pub pid: u32,
    pub boot_id: String,
    pub session_dir: PathBuf,
    pub socket_name: String,
    pub previous_xdg_config: Option<String>,
    pub saved_brightness: Option<(u64, u64)>,
    pub armed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StaleRollbackOutcome {
    Clean,
    ReclaimedFromPreviousBoot,
    ReclaimedDeadSession { previous_pid: u32 },
    ActiveSessionConflict { active_pid: u32 },
}

pub(crate) struct RollbackGuard {
    marker_path: PathBuf,
    record: RollbackRecord,
    disarmed: bool,
}

impl RollbackGuard {
    /// Inspect an existing rollback marker before arming a new one-shot session.
    pub(crate) fn inspect_and_reclaim_stale(
        marker_path: &Path,
        current_boot_id: &str,
        pid_alive: impl Fn(u32) -> bool,
    ) -> Result<StaleRollbackOutcome> {
        let meta = match fs::symlink_metadata(marker_path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(StaleRollbackOutcome::Clean);
            }
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("refusing non-regular rollback marker".into());
        }
        let raw = fs::read_to_string(marker_path)?;
        let rec: RollbackRecord = serde_json::from_str(&raw)?;
        if rec.schema != ROLLBACK_SCHEMA {
            return Err("unexpected rollback marker schema".into());
        }
        if rec.boot_id != current_boot_id {
            cleanup_session_files(&rec.session_dir, &rec.socket_name);
            let _ = fs::remove_file(marker_path);
            return Ok(StaleRollbackOutcome::ReclaimedFromPreviousBoot);
        }
        if pid_alive(rec.pid) {
            return Ok(StaleRollbackOutcome::ActiveSessionConflict {
                active_pid: rec.pid,
            });
        }
        cleanup_session_files(&rec.session_dir, &rec.socket_name);
        let _ = fs::remove_file(marker_path);
        Ok(StaleRollbackOutcome::ReclaimedDeadSession {
            previous_pid: rec.pid,
        })
    }

    /// Arm a one-shot rollback guard using exclusive file creation (`create_new`).
    pub(crate) fn arm(marker_path: PathBuf, record: RollbackRecord) -> Result<Self> {
        if let Some(parent) = marker_path.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::symlink_metadata(&marker_path).is_ok() {
            return Err("rollback marker already exists".into());
        }
        let payload = serde_json::to_vec_pretty(&record)?;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut file = opts.open(&marker_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(Self {
            marker_path,
            record,
            disarmed: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn record(&self) -> &RollbackRecord {
        &self.record
    }

    /// Explicitly disarm and clean up isolated session files. Safe to call once;
    /// subsequent calls (including `Drop`) are no-ops.
    pub(crate) fn disarm(&mut self) {
        if self.disarmed {
            return;
        }
        self.disarmed = true;
        cleanup_session_files(&self.record.session_dir, &self.record.socket_name);
        let _ = fs::remove_file(&self.marker_path);
    }
}

impl Drop for RollbackGuard {
    fn drop(&mut self) {
        self.disarm();
    }
}

fn cleanup_session_files(session_dir: &Path, socket_name: &str) {
    let known_files = [
        "kwinoutputconfig.json",
        "kwinrc",
        "kwinrulesrc",
        "ready",
        socket_name,
    ];
    for name in known_files {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            continue;
        }
        let path = session_dir.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_symlink()) {
            let _ = fs::remove_file(&path);
        }
    }
    let _ = fs::remove_dir(session_dir);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn current_boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "unknown-boot".to_owned())
}

// ============================================================================
// DRM Plane Probing & Direct-Scanout A/B Telemetry Parity (matches odin_sway)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum CompositorKind {
    Kwin,
    Sway,
    SwayVk,
}

impl CompositorKind {
    #[cfg(test)]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Kwin => "kwin",
            Self::Sway => "sway",
            Self::SwayVk => "sway-vk",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectScanoutState {
    DirectScanoutActive,
    GpuComposited,
    Intermittent,
    Unconfirmed,
    Virtual,
}

/// Exact row emitted by `tools/odin3-planes.c` (one JSON object per line).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "DrmPlaneSnapshotWire")]
pub(crate) struct DrmPlaneSnapshot {
    pub t_ns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_ts_ns: Option<u64>,
    pub plane: u32,
    #[serde(rename = "type")]
    pub plane_type: String,
    pub crtc: u32,
    pub panel_crtc: u32,
    pub fb: u32,
    pub stable: bool,
    pub rotation_mask: u64,
    pub source_xywh: [f64; 4],
    pub origin: [i32; 2],
    pub destination: [u32; 2],
    #[serde(default)]
    pub zpos: Option<u64>,
    #[serde(default)]
    pub alpha: Option<u64>,
    #[serde(default)]
    pub pixel_blend_mode: Option<u64>,
    #[serde(default)]
    pub buffer: Option<[u32; 2]>,
    #[serde(default)]
    pub fourcc: Option<String>,
    #[serde(default)]
    pub modifier: Option<String>,
    #[serde(default)]
    pub qcom_compressed: Option<bool>,
}

// The real odin3-planes sender emits both fb and fb_id for the same value.
// Decode them independently so legacy single fields work, matching pairs work,
// and contradictory or malformed evidence is rejected rather than guessed.
#[derive(Deserialize)]
struct DrmPlaneSnapshotWire {
    t_ns: u64,
    #[serde(default)]
    sample_ts_ns: Option<u64>,
    plane: u32,
    #[serde(rename = "type")]
    plane_type: String,
    crtc: u32,
    panel_crtc: u32,
    #[serde(default, deserialize_with = "present_plane_fb")]
    fb: Option<u32>,
    #[serde(default, deserialize_with = "present_plane_fb")]
    fb_id: Option<u32>,
    stable: bool,
    rotation_mask: u64,
    source_xywh: [f64; 4],
    origin: [i32; 2],
    destination: [u32; 2],
    #[serde(default)]
    zpos: Option<u64>,
    #[serde(default)]
    alpha: Option<u64>,
    #[serde(default)]
    pixel_blend_mode: Option<u64>,
    #[serde(default)]
    buffer: Option<[u32; 2]>,
    #[serde(default)]
    fourcc: Option<String>,
    #[serde(default)]
    modifier: Option<String>,
    #[serde(default)]
    qcom_compressed: Option<bool>,
}
fn present_plane_fb<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u32>, D::Error> {
    u32::deserialize(d).map(Some)
}
impl TryFrom<DrmPlaneSnapshotWire> for DrmPlaneSnapshot {
    type Error = &'static str;
    fn try_from(w: DrmPlaneSnapshotWire) -> std::result::Result<Self, Self::Error> {
        let fb = match (w.fb, w.fb_id) {
            (Some(a), Some(b)) if a == b => a,
            (Some(a), None) | (None, Some(a)) => a,
            (Some(_), Some(_)) => return Err("conflicting DRM plane fb and fb_id"),
            (None, None) => return Err("missing DRM plane fb and fb_id"),
        };
        Ok(Self { t_ns: w.t_ns, sample_ts_ns: w.sample_ts_ns, plane: w.plane,
            plane_type: w.plane_type, crtc: w.crtc, panel_crtc: w.panel_crtc, fb,
            stable: w.stable, rotation_mask: w.rotation_mask, source_xywh: w.source_xywh,
            origin: w.origin, destination: w.destination, zpos: w.zpos, alpha: w.alpha,
            pixel_blend_mode: w.pixel_blend_mode, buffer: w.buffer, fourcc: w.fourcc,
            modifier: w.modifier, qcom_compressed: w.qcom_compressed })
    }
}

/// Classification of one KMS plane observation (parity with `odin3-scanout-test.py::panel_sample`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlaneSampleKind {
    RotatedPrimary(PlaneSignature),
    PreRotatedPrimary(PlaneSignature),
    Overlay,
    MultiplePrimaries,
    Blended,
    Different,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PlaneSignature {
    pub crtc: u32,
    pub plane: u32,
    pub rotation_mask: u64,
    pub fourcc: String,
    pub modifier: Option<String>,
    pub fb: u32,
}

pub(crate) fn parse_drm_plane_ndjson(raw: &str) -> Result<Vec<DrmPlaneSnapshot>> {
    let mut rows = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        rows.push(serde_json::from_str::<DrmPlaneSnapshot>(trimmed)?);
    }
    Ok(rows)
}

/// Classify a single DRM plane snapshot without guessing ownership from FPS or renderer.
pub(crate) fn classify_drm_planes(
    rows: &[DrmPlaneSnapshot],
    expected_buffer: [u32; 2],
    wl_transform: u32,
    window_ns: Option<[u64; 2]>,
) -> PlaneSampleKind {
    if rows.is_empty() {
        return PlaneSampleKind::Unknown;
    }
    // Reject duplicate plane IDs or zero IDs.
    let mut seen_planes = std::collections::HashSet::new();
    let mut panel_crtc: Option<u32> = None;
    for r in rows {
        if r.plane == 0 || r.crtc == 0 || r.panel_crtc == 0 || !seen_planes.insert(r.plane) {
            return PlaneSampleKind::Unknown;
        }
        match panel_crtc {
            None => panel_crtc = Some(r.panel_crtc),
            Some(prev) if prev != r.panel_crtc => return PlaneSampleKind::Unknown,
            Some(_) => {}
        }
    }
    let Some(panel_crtc) = panel_crtc else {
        return PlaneSampleKind::Unknown;
    };
    let attached: Vec<&DrmPlaneSnapshot> = rows.iter().filter(|r| r.crtc == panel_crtc).collect();
    if attached.is_empty() {
        return PlaneSampleKind::Unknown;
    }
    for r in &attached {
        if !r.stable {
            return PlaneSampleKind::Unknown;
        }
        if let Some([start, end]) = window_ns {
            if r.t_ns < start || r.t_ns > end {
                return PlaneSampleKind::Unknown;
            }
        }
    }
    if attached.iter().any(|r| r.plane_type == "overlay") {
        return PlaneSampleKind::Overlay;
    }
    let non_cursor: Vec<&DrmPlaneSnapshot> = attached
        .into_iter()
        .filter(|r| r.plane_type != "cursor")
        .collect();
    let primary_count = non_cursor
        .iter()
        .filter(|r| r.plane_type == "primary")
        .count();
    if primary_count > 1 {
        return PlaneSampleKind::MultiplePrimaries;
    }
    if non_cursor.len() != 1 || non_cursor[0].plane_type != "primary" {
        return PlaneSampleKind::Unknown;
    }
    let p = non_cursor[0];
    if p.alpha.is_some_and(|a| a != 65535) {
        return PlaneSampleKind::Blended;
    }
    let (Some(buffer), Some(fourcc)) = (p.buffer, p.fourcc.as_ref()) else {
        return PlaneSampleKind::Unknown;
    };
    if p.fb == 0 {
        return PlaneSampleKind::Unknown;
    }
    let expected_src = [0.0, 0.0, f64::from(expected_buffer[0]), f64::from(expected_buffer[1])];
    if buffer != expected_buffer
        || p.source_xywh != expected_src
        || p.origin != [0, 0]
        || p.destination != [PANEL_PHYS_WIDTH, PANEL_PHYS_HEIGHT]
    {
        return PlaneSampleKind::Different;
    }
    let sig = PlaneSignature {
        crtc: p.crtc,
        plane: p.plane,
        rotation_mask: p.rotation_mask,
        fourcc: fourcc.clone(),
        modifier: p.modifier.clone(),
        fb: p.fb,
    };
    if expected_buffer == [LOGICAL_WIDTH, LOGICAL_HEIGHT]
        && wl_transform == 0
        && matches!(p.rotation_mask, DRM_MODE_ROTATE_90 | DRM_MODE_ROTATE_270)
    {
        PlaneSampleKind::RotatedPrimary(sig)
    } else if expected_buffer == [PANEL_PHYS_WIDTH, PANEL_PHYS_HEIGHT]
        && matches!(wl_transform, 1 | 3)
        && p.rotation_mask == DRM_MODE_ROTATE_0
    {
        PlaneSampleKind::PreRotatedPrimary(sig)
    } else {
        PlaneSampleKind::Different
    }
}

/// Frame time percentiles in milliseconds (nearest-rank, matching `odin3-scanout-test.py`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct FrameTimePercentiles {
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

impl FrameTimePercentiles {
    pub(crate) fn from_intervals_ns(intervals_ns: &[u64]) -> Self {
        if intervals_ns.is_empty() {
            return Self {
                p50_ms: None,
                p95_ms: None,
                p99_ms: None,
                max_ms: None,
            };
        }
        let mut sorted = intervals_ns.to_vec();
        sorted.sort_unstable();
        let rank = |q: usize| -> f64 {
            let idx = (sorted.len() * q).div_ceil(100).saturating_sub(1);
            round_ms(sorted[idx])
        };
        Self {
            p50_ms: Some(rank(50)),
            p95_ms: Some(rank(95)),
            p99_ms: Some(rank(99)),
            max_ms: sorted.last().copied().map(round_ms),
        }
    }

    #[cfg(test)]
    pub(crate) fn as_interval_ms_array(&self) -> Option<[f64; 3]> {
        Some([self.p50_ms?, self.p95_ms?, self.p99_ms?])
    }
}

fn round_ms(ns: u64) -> f64 {
    ((ns as f64 / 1_000_000.0) * 1000.0).round() / 1000.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FrameCounters {
    pub submitted: u64,
    pub presented: u64,
    pub dropped: u64,
    pub discarded: u64,
    pub timed_out: u64,
    pub missed_slots: u64,
    pub zero_copy: u64,
    pub hardware: u64,
    pub vsync: u64,
    pub long_intervals: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SystemMetrics {
    pub power_watts: Option<f64>,
    pub cpu_one_core_pct: Option<f64>,
    pub gpu_busy_pct: Option<f64>,
    /// Optional: KWin with DRM capabilities may deny `smaps_rollup` reads.
    pub compositor_pss_kib: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DisplayFeatureFlags {
    pub hdr_requested: bool,
    pub hdr_active: Option<bool>,
    pub hdr_metadata_property: Option<bool>,
    pub plane_color_pipeline: Option<bool>,
    pub vrr_requested: bool,
    pub vrr_active: Option<bool>,
    pub tearing_allowed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PhaseTelemetry {
    pub submitted: u64,
    pub presented: u64,
    pub dropped: u64,
    pub zero: u64,
    pub hardware: u64,
    pub long: u64,
    pub interval_ms: [f64; 3],
    pub verdict: String,
    pub observations: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ThreePhaseSummary {
    pub full: PhaseTelemetry,
    pub menu: PhaseTelemetry,
    pub resumed: PhaseTelemetry,
}

/// Unified A/B telemetry report shared between KWin and Sway runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct TelemetryReport {
    pub schema: String,
    pub compositor: CompositorKind,
    pub variant: String,
    pub scope: String,
    pub output: String,
    pub output_hz: u16,
    pub pre_rotated: bool,
    pub scanout_state: DirectScanoutState,
    pub direct_scanout_active: bool,
    pub verdict: String,
    pub frame_time_ms: FrameTimePercentiles,
    pub frames: FrameCounters,
    pub metrics: SystemMetrics,
    pub display_flags: DisplayFeatureFlags,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phases: Option<ThreePhaseSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planes: Vec<DrmPlaneSnapshot>,
}

impl TelemetryReport {
    /// Evaluate direct-scanout state strictly from presentation counters and
    /// independent DRM plane observations (never guessed from FPS or renderer).
    pub(crate) fn evaluate_scanout_state(
        is_panel: bool,
        frames: &FrameCounters,
        plane_samples: &[PlaneSampleKind],
        streak_frames: u64,
    ) -> (DirectScanoutState, &'static str) {
        if !is_panel {
            return (DirectScanoutState::Virtual, "virtual");
        }
        if frames.presented == 0 {
            return (DirectScanoutState::Unconfirmed, "insufficient");
        }
        if frames.zero_copy == 0 {
            return (DirectScanoutState::GpuComposited, "no-zero-copy");
        }
        if frames.zero_copy != frames.presented {
            return (DirectScanoutState::Intermittent, "intermittent");
        }
        if plane_samples
            .iter()
            .any(|s| matches!(s, PlaneSampleKind::Overlay))
        {
            return (DirectScanoutState::GpuComposited, "overlay-present");
        }
        if plane_samples
            .iter()
            .any(|s| matches!(s, PlaneSampleKind::MultiplePrimaries))
        {
            return (DirectScanoutState::Unconfirmed, "ambiguous-primary");
        }
        if plane_samples
            .iter()
            .any(|s| matches!(s, PlaneSampleKind::Blended))
        {
            return (DirectScanoutState::GpuComposited, "blended");
        }
        let mut consistent_sig: Option<(u32, u32, u64, &str, Option<&str>)> = None;
        let mut fbs = std::collections::HashSet::new();
        for sample in plane_samples {
            let sig = match sample {
                PlaneSampleKind::RotatedPrimary(s) | PlaneSampleKind::PreRotatedPrimary(s) => s,
                _ => return (DirectScanoutState::Unconfirmed, "insufficient"),
            };
            let key = (
                sig.crtc,
                sig.plane,
                sig.rotation_mask,
                sig.fourcc.as_str(),
                sig.modifier.as_deref(),
            );
            match consistent_sig {
                None => consistent_sig = Some(key),
                Some(prev) if prev != key => {
                    return (DirectScanoutState::Unconfirmed, "insufficient");
                }
                Some(_) => {}
            }
            fbs.insert(sig.fb);
        }
        let all_hw = frames.hardware == frames.presented;
        let lossless = frames.dropped == 0 && frames.submitted == frames.presented;
        if plane_samples.len() >= 3
            && fbs.len() >= 2
            && frames.zero_copy >= streak_frames
            && all_hw
            && lossless
        {
            (DirectScanoutState::DirectScanoutActive, "primary-consistent")
        } else {
            (DirectScanoutState::Unconfirmed, "insufficient")
        }
    }

    /// Convert a Sway run object from `docs/odin3-internal-panel.json` (emitted by
    /// `tools/odin3-panel-report.py`) into the unified [`TelemetryReport`] schema.
    pub(crate) fn from_sway_panel_run(run: &Value) -> Result<Self> {
        let compositor = match run["compositor"].as_str() {
            Some("sway") => CompositorKind::Sway,
            Some("sway-vk") => CompositorKind::SwayVk,
            Some("kwin") => CompositorKind::Kwin,
            _ => return Err("unknown compositor in panel run".into()),
        };
        let variant = run["variant"]
            .as_str()
            .ok_or("missing variant")?
            .to_owned();
        let output_hz = u16::try_from(run["output_hz"].as_u64().ok_or("missing output_hz")?)?;
        let pre_rotated = run["pre_rotated"].as_bool().ok_or("missing pre_rotated")?;
        let totals = &run["totals"];
        let discarded = totals["discarded"].as_u64().unwrap_or(0);
        let timed_out = totals["timed_out"].as_u64().unwrap_or(0);
        let hw_clock = totals["hw_clock"].as_u64().unwrap_or(0);
        let hw_completion = totals["hw_completion"].as_u64().unwrap_or(0);

        let parse_phase = |name: &str| -> Result<PhaseTelemetry> {
            let p = &run["phases"][name];
            let submitted = p["submitted"].as_u64().ok_or("missing phase submitted")?;
            let presented = p["presented"].as_u64().ok_or("missing phase presented")?;
            let arr = p["interval_ms"]
                .as_array()
                .ok_or("missing phase interval_ms")?;
            if arr.len() != 3 {
                return Err("expected [p50, p95, p99] interval_ms".into());
            }
            let interval_ms = [
                arr[0].as_f64().ok_or("invalid p50")?,
                arr[1].as_f64().ok_or("invalid p95")?,
                arr[2].as_f64().ok_or("invalid p99")?,
            ];
            Ok(PhaseTelemetry {
                submitted,
                presented,
                dropped: submitted.saturating_sub(presented),
                zero: p["zero"].as_u64().unwrap_or(0),
                hardware: p["hardware"].as_u64().unwrap_or(0),
                long: p["long"].as_u64().unwrap_or(0),
                interval_ms,
                verdict: p["verdict"].as_str().unwrap_or("unknown").to_owned(),
                observations: p["observations"].as_u64().unwrap_or(0) as usize,
            })
        };

        let full = parse_phase("full")?;
        let menu = parse_phase("menu")?;
        let resumed = parse_phase("resumed")?;

        let verdict = full.verdict.clone();
        let scanout_state = match verdict.as_str() {
            "primary-consistent" => DirectScanoutState::DirectScanoutActive,
            "no-zero-copy" | "overlay-present" | "blended" => DirectScanoutState::GpuComposited,
            "intermittent" => DirectScanoutState::Intermittent,
            _ => DirectScanoutState::Unconfirmed,
        };
        let pss = run["pss_kib"]
            .as_array()
            .and_then(|a| a.iter().filter_map(Value::as_u64).max());

        let frames = FrameCounters {
            submitted: totals["submitted"].as_u64().unwrap_or(0),
            presented: totals["presented"].as_u64().unwrap_or(0),
            dropped: discarded.saturating_add(timed_out),
            discarded,
            timed_out,
            missed_slots: totals["missed_slots"].as_u64().unwrap_or(0),
            zero_copy: totals["zero_copy"].as_u64().unwrap_or(0),
            hardware: hw_clock.min(hw_completion),
            vsync: totals["vsync"].as_u64().unwrap_or(0),
            long_intervals: full.long + menu.long + resumed.long,
        };

        let frame_time_ms = FrameTimePercentiles {
            p50_ms: Some(full.interval_ms[0]),
            p95_ms: Some(full.interval_ms[1]),
            p99_ms: Some(full.interval_ms[2]),
            max_ms: run["phases"]["full"]["max_interval_ms"].as_f64(),
        };

        Ok(Self {
            schema: TELEMETRY_SCHEMA.to_owned(),
            compositor,
            variant,
            scope: "panel".to_owned(),
            output: PANEL_CONNECTOR.to_owned(),
            output_hz,
            pre_rotated,
            direct_scanout_active: scanout_state == DirectScanoutState::DirectScanoutActive,
            scanout_state,
            verdict,
            frame_time_ms,
            frames,
            metrics: SystemMetrics {
                power_watts: None,
                cpu_one_core_pct: run["cpu_one_core_pct"].as_f64(),
                gpu_busy_pct: None,
                compositor_pss_kib: pss,
            },
            display_flags: DisplayFeatureFlags::default(),
            phases: Some(ThreePhaseSummary {
                full,
                menu,
                resumed,
            }),
            planes: Vec::new(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScanoutParity {
    BothDirect,
    SwayOnly,
    KwinOnly,
    NeitherDirect,
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AbComparison {
    pub schema: String,
    pub comparable: bool,
    pub baseline_compositor: CompositorKind,
    pub candidate_compositor: CompositorKind,
    pub output_hz: u16,
    pub scanout_parity: ScanoutParity,
    pub p50_delta_ms: Option<f64>,
    pub p95_delta_ms: Option<f64>,
    pub p99_delta_ms: Option<f64>,
    pub dropped_delta: i64,
    pub power_delta_watts: Option<f64>,
    pub cpu_delta_pct: Option<f64>,
    pub gpu_delta_pct: Option<f64>,
}

/// Compare a Sway baseline report against a KWin candidate report.
pub(crate) fn compare_ab(sway: &TelemetryReport, kwin: &TelemetryReport) -> AbComparison {
    let comparable = sway.schema == TELEMETRY_SCHEMA
        && kwin.schema == TELEMETRY_SCHEMA
        && sway.scope == kwin.scope
        && sway.output_hz == kwin.output_hz
        && sway.pre_rotated == kwin.pre_rotated;

    let scanout_parity = match (sway.scanout_state, kwin.scanout_state) {
        (DirectScanoutState::DirectScanoutActive, DirectScanoutState::DirectScanoutActive) => {
            ScanoutParity::BothDirect
        }
        (DirectScanoutState::DirectScanoutActive, DirectScanoutState::GpuComposited) => {
            ScanoutParity::SwayOnly
        }
        (DirectScanoutState::GpuComposited, DirectScanoutState::DirectScanoutActive) => {
            ScanoutParity::KwinOnly
        }
        (DirectScanoutState::GpuComposited, DirectScanoutState::GpuComposited) => {
            ScanoutParity::NeitherDirect
        }
        _ => ScanoutParity::Unconfirmed,
    };

    let diff_opt = |a: Option<f64>, b: Option<f64>| -> Option<f64> {
        Some(((b? - a?) * 1000.0).round() / 1000.0)
    };

    AbComparison {
        schema: TELEMETRY_SCHEMA.to_owned(),
        comparable,
        baseline_compositor: sway.compositor,
        candidate_compositor: kwin.compositor,
        output_hz: kwin.output_hz,
        scanout_parity,
        p50_delta_ms: diff_opt(sway.frame_time_ms.p50_ms, kwin.frame_time_ms.p50_ms),
        p95_delta_ms: diff_opt(sway.frame_time_ms.p95_ms, kwin.frame_time_ms.p95_ms),
        p99_delta_ms: diff_opt(sway.frame_time_ms.p99_ms, kwin.frame_time_ms.p99_ms),
        dropped_delta: (kwin.frames.dropped as i64) - (sway.frames.dropped as i64),
        power_delta_watts: diff_opt(sway.metrics.power_watts, kwin.metrics.power_watts),
        cpu_delta_pct: diff_opt(sway.metrics.cpu_one_core_pct, kwin.metrics.cpu_one_core_pct),
        gpu_delta_pct: diff_opt(sway.metrics.gpu_busy_pct, kwin.metrics.gpu_busy_pct),
    }
}

/// Read-only sysfs probe helpers for power (Watts) and GPU utilization (%).
pub(crate) fn parse_power_supply_watts(
    power_now_uw: Option<&str>,
    current_now_ua: Option<&str>,
    voltage_now_uv: Option<&str>,
) -> Option<f64> {
    if let Some(uw) = power_now_uw.and_then(|s| s.trim().parse::<i64>().ok()) {
        let w = (uw.unsigned_abs() as f64) / 1_000_000.0;
        if w.is_finite() && w > 0.0 && w < 100.0 {
            return Some((w * 1000.0).round() / 1000.0);
        }
    }
    let ua = current_now_ua?.trim().parse::<i64>().ok()?.unsigned_abs() as f64;
    let uv = voltage_now_uv?.trim().parse::<i64>().ok()?.unsigned_abs() as f64;
    let w = (ua * uv) / 1_000_000_000_000.0;
    (w.is_finite() && w > 0.0 && w < 100.0).then(|| (w * 1000.0).round() / 1000.0)
}

pub(crate) fn parse_gpu_busy_pct(raw: &str) -> Option<f64> {
    // Supports Qualcomm kgsl ("42 %") and devfreq gpubusy ("<busy> <total>").
    let trimmed = raw.trim();
    if let Some(pct_str) = trimmed.strip_suffix('%') {
        let v = pct_str.trim().parse::<f64>().ok()?;
        return (v.is_finite() && (0.0..=100.0).contains(&v)).then(|| (v * 10.0).round() / 10.0);
    }
    let mut parts = trimmed.split_ascii_whitespace();
    let busy: f64 = parts.next()?.parse().ok()?;
    let total: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !busy.is_finite() || !total.is_finite() || total <= 0.0 {
        return None;
    }
    let pct = (busy / total) * 100.0;
    (0.0..=100.0).contains(&pct).then(|| (pct * 10.0).round() / 10.0)
}

/// Parsed options for `--odin-kwin-telemetry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TelemetryCliOptions {
    pub planes_path: Option<PathBuf>,
    pub baseline_path: Option<PathBuf>,
    pub attach: bool,
    pub wayland_socket: Option<String>,
    pub duration_ms: u64,
    pub compositor: CompositorKind,
    pub hz: u16,
    pub headless: bool,
}

impl TelemetryCliOptions {
    pub(crate) fn parse(args: &[impl AsRef<OsStr>]) -> Result<Self> {
        let mut iter = args.iter().map(|s| s.as_ref().to_str()).peekable();
        let mut opts = Self {
            planes_path: None,
            baseline_path: None,
            attach: false,
            wayland_socket: None,
            duration_ms: 3_000,
            compositor: CompositorKind::Kwin,
            hz: 120,
            headless: false,
        };
        while let Some(arg) = iter.next() {
            match arg {
                Some("--planes") => {
                    let p = iter.next().flatten().ok_or("missing --planes path")?;
                    opts.planes_path = Some(PathBuf::from(p));
                }
                Some("--sway-baseline") => {
                    let p = iter.next().flatten().ok_or("missing --sway-baseline path")?;
                    opts.baseline_path = Some(PathBuf::from(p));
                }
                Some("--attach") => {
                    opts.attach = true;
                    if let Some(Some(next)) = iter.peek().copied() {
                        if !next.starts_with("--") {
                            let sock = iter.next().flatten().ok_or("missing --attach socket")?;
                            if !is_safe_socket_name(sock) {
                                return Err("invalid --attach Wayland socket name".into());
                            }
                            opts.wayland_socket = Some(sock.to_owned());
                        }
                    }
                }
                Some("--duration-ms") => {
                    let raw = iter.next().flatten().ok_or("missing --duration-ms value")?;
                    let ms: u64 = raw.parse().map_err(|_| "invalid --duration-ms value")?;
                    if !(100..=60_000).contains(&ms) {
                        return Err("--duration-ms must be between 100 and 60000".into());
                    }
                    opts.duration_ms = ms;
                }
                Some("--compositor") => {
                    let raw = iter.next().flatten().ok_or("missing --compositor value")?;
                    opts.compositor = match raw {
                        "kwin" => CompositorKind::Kwin,
                        "sway" => CompositorKind::Sway,
                        "sway-vk" => CompositorKind::SwayVk,
                        _ => return Err("--compositor must be kwin, sway, or sway-vk".into()),
                    };
                }
                Some("--60hz") => opts.hz = 60,
                Some("--120hz") => opts.hz = 120,
                Some("--virtual") => opts.headless = true,
                _ => return Err("unknown --odin-kwin-telemetry option".into()),
            }
        }
        Ok(opts)
    }
}

/// Bitmask constants matching `wp_presentation_feedback::Kind`.
pub(crate) const WP_PRESENT_VSYNC: u32 = 0x1;
pub(crate) const WP_PRESENT_HW_CLOCK: u32 = 0x2;
pub(crate) const WP_PRESENT_HW_COMPLETION: u32 = 0x4;
pub(crate) const WP_PRESENT_ZERO_COPY: u32 = 0x8;

/// Cross-platform accumulator for `wp_presentation_feedback` timestamps & flags.
#[derive(Clone, Debug)]
pub(crate) struct PresentationAccumulator {
    expected_period_ns: u64,
    last_present_ns: Option<u64>,
    pub first_present_ns: Option<u64>,
    pub intervals_ns: Vec<u64>,
    pub frames: FrameCounters,
}

impl PresentationAccumulator {
    pub(crate) fn new(hz: u16) -> Self {
        let hz = u64::from(hz.max(1));
        Self {
            expected_period_ns: 1_000_000_000 / hz,
            last_present_ns: None,
            first_present_ns: None,
            intervals_ns: Vec::new(),
            frames: FrameCounters::default(),
        }
    }

    pub(crate) fn on_submitted(&mut self) {
        self.frames.submitted = self.frames.submitted.saturating_add(1);
    }

    pub(crate) fn on_presented(&mut self, ts_ns: u64, kind_bits: u32) {
        self.frames.presented = self.frames.presented.saturating_add(1);
        if kind_bits & WP_PRESENT_VSYNC != 0 {
            self.frames.vsync = self.frames.vsync.saturating_add(1);
        }
        if (kind_bits & WP_PRESENT_HW_CLOCK != 0) && (kind_bits & WP_PRESENT_HW_COMPLETION != 0) {
            self.frames.hardware = self.frames.hardware.saturating_add(1);
        }
        if kind_bits & WP_PRESENT_ZERO_COPY != 0 {
            self.frames.zero_copy = self.frames.zero_copy.saturating_add(1);
        }
        if self.first_present_ns.is_none() {
            self.first_present_ns = Some(ts_ns);
        }
        if let Some(prev) = self.last_present_ns {
            if ts_ns > prev {
                let dt = ts_ns - prev;
                self.intervals_ns.push(dt);
                let long_threshold = self.expected_period_ns.saturating_mul(3) / 2;
                if dt > long_threshold {
                    self.frames.long_intervals = self.frames.long_intervals.saturating_add(1);
                    let slots = (dt + self.expected_period_ns / 2) / self.expected_period_ns.max(1);
                    self.frames.missed_slots = self
                        .frames
                        .missed_slots
                        .saturating_add(slots.saturating_sub(1));
                }
            }
        }
        self.last_present_ns = Some(ts_ns);
    }

    pub(crate) fn on_discarded(&mut self) {
        self.frames.discarded = self.frames.discarded.saturating_add(1);
        self.frames.dropped = self
            .frames
            .discarded
            .saturating_add(self.frames.timed_out);
    }

    pub(crate) fn window_ns(&self) -> Option<[u64; 2]> {
        Some([self.first_present_ns?, self.last_present_ns?])
    }
}

/// Partition multi-sample `odin3-planes` NDJSON rows into per-snapshot batches.
pub(crate) fn group_plane_samples(rows: &[DrmPlaneSnapshot]) -> Vec<Vec<DrmPlaneSnapshot>> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut batches: Vec<Vec<DrmPlaneSnapshot>> = Vec::new();
    let mut current: Vec<DrmPlaneSnapshot> = Vec::new();
    let mut current_sample_ts: Option<u64> = None;
    let mut seen_planes = std::collections::HashSet::new();
    let mut last_t_ns: u64 = 0;

    for row in rows {
        let start_new = if let Some(sts) = row.sample_ts_ns {
            current_sample_ts.is_some_and(|prev| prev != sts)
        } else {
            !current.is_empty()
                && (seen_planes.contains(&row.plane)
                    || row.t_ns.abs_diff(last_t_ns) > 2_000_000)
        };
        if start_new && !current.is_empty() {
            batches.push(std::mem::take(&mut current));
            seen_planes.clear();
        }
        current_sample_ts = row.sample_ts_ns;
        seen_planes.insert(row.plane);
        last_t_ns = row.t_ns;
        current.push(row.clone());
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

/// Classify each snapshot batch from multi-sample `odin3-planes` output.
pub(crate) fn classify_live_plane_samples(
    rows: &[DrmPlaneSnapshot],
    window_ns: Option<[u64; 2]>,
) -> Vec<PlaneSampleKind> {
    group_plane_samples(rows)
        .into_iter()
        .map(|batch| {
            let primary = classify_drm_planes(&batch, [LOGICAL_WIDTH, LOGICAL_HEIGHT], 0, window_ns);
            if matches!(primary, PlaneSampleKind::Different) {
                // Also recognize pre-rotated 1080x1920 primary scanout and
                // hardware-scaled rotated primary scanout (bw <= 1920 && bh <= 1088).
                let pre_rot = classify_drm_planes(
                    &batch,
                    [PANEL_PHYS_WIDTH, PANEL_PHYS_HEIGHT],
                    3,
                    window_ns,
                );
                if matches!(pre_rot, PlaneSampleKind::PreRotatedPrimary(_)) {
                    return pre_rot;
                }
                if let Some(p) = batch.iter().find(|r| {
                    r.plane_type == "primary"
                        && r.stable
                        && r.fb != 0
                        && r.origin == [0, 0]
                        && r.destination == [PANEL_PHYS_WIDTH, PANEL_PHYS_HEIGHT]
                        && matches!(r.rotation_mask, DRM_MODE_ROTATE_90 | DRM_MODE_ROTATE_270)
                        && r.buffer.is_some_and(|[bw, bh]| bw > 0 && bh > 0 && bw <= LOGICAL_WIDTH && bh <= 1088)
                }) {
                    if let Some(fourcc) = p.fourcc.as_ref() {
                        return PlaneSampleKind::RotatedPrimary(PlaneSignature {
                            crtc: p.crtc,
                            plane: p.plane,
                            rotation_mask: p.rotation_mask,
                            fourcc: fourcc.clone(),
                            modifier: p.modifier.clone(),
                            fb: p.fb,
                        });
                    }
                }
            }
            primary
        })
        .collect()
}

// ============================================================================
// Linux ARM64 Standalone Supervisor & CLI Handlers
// ============================================================================

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod live_telemetry {
    use super::*;
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::time::Instant;
    use wayland_client::{
        Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{
            wl_buffer, wl_callback, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool,
            wl_surface,
        },
    };
    use wayland_protocols::wp::presentation_time::client::{
        wp_presentation, wp_presentation_feedback,
    };
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
        zwlr_layer_surface_v1::{self as layer_surface, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
    };

    struct ProbeState {
        clock_id: Option<u32>,
        configured: bool,
        closed: bool,
        frame_ready: bool,
        acc: PresentationAccumulator,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ProbeState {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(ProbeState: ignore wl_compositor::WlCompositor);
    delegate_noop!(ProbeState: ignore wl_region::WlRegion);
    delegate_noop!(ProbeState: ignore wl_surface::WlSurface);
    delegate_noop!(ProbeState: ignore wl_shm::WlShm);
    delegate_noop!(ProbeState: ignore wl_shm_pool::WlShmPool);
    delegate_noop!(ProbeState: ignore wl_buffer::WlBuffer);
    delegate_noop!(ProbeState: ignore ZwlrLayerShellV1);

    impl Dispatch<ZwlrLayerSurfaceV1, ()> for ProbeState {
        fn event(
            state: &mut Self,
            layer: &ZwlrLayerSurfaceV1,
            event: layer_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                layer_surface::Event::Configure { serial, .. } => {
                    layer.ack_configure(serial);
                    state.configured = true;
                }
                layer_surface::Event::Closed => {
                    state.closed = true;
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wl_callback::WlCallback, ()> for ProbeState {
        fn event(
            state: &mut Self,
            _: &wl_callback::WlCallback,
            event: wl_callback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, wl_callback::Event::Done { .. }) {
                state.frame_ready = true;
            }
        }
    }

    impl Dispatch<wp_presentation::WpPresentation, ()> for ProbeState {
        fn event(
            state: &mut Self,
            _: &wp_presentation::WpPresentation,
            event: wp_presentation::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wp_presentation::Event::ClockId { clk_id } = event {
                state.clock_id = Some(clk_id);
            }
        }
    }

    impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, ()> for ProbeState {
        fn event(
            state: &mut Self,
            _: &wp_presentation_feedback::WpPresentationFeedback,
            event: wp_presentation_feedback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wp_presentation_feedback::Event::Presented {
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                    flags,
                    ..
                } => {
                    if state.clock_id.is_none()
                        || state.clock_id == Some(libc::CLOCK_MONOTONIC as u32)
                    {
                        let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                        let ts_ns = secs
                            .saturating_mul(1_000_000_000)
                            .saturating_add(u64::from(tv_nsec));
                        let bits = match flags {
                            WEnum::Value(k) => k.bits(),
                            WEnum::Unknown(raw) => raw,
                        };
                        state.acc.on_presented(ts_ns, bits);
                    }
                }
                wp_presentation_feedback::Event::Discarded => {
                    state.acc.on_discarded();
                }
                _ => {}
            }
        }
    }

    fn create_1x1_transparent_memfd() -> io::Result<OwnedFd> {
        let name = c"aurora-telemetry-shm";
        // SAFETY: valid NUL-terminated C string and standard Linux memfd flag.
        let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly created valid file descriptor owned exclusively here.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: `ftruncate` on a fresh 4-byte memfd zero-fills one ARGB8888 pixel.
        if unsafe { libc::ftruncate(owned.as_raw_fd(), 4) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(owned)
    }

    fn connect_wayland(socket: Option<&str>) -> Result<Connection> {
        if let Some(name) = socket {
            let runtime = env::var_os("XDG_RUNTIME_DIR")
                .ok_or("XDG_RUNTIME_DIR is required when --attach specifies a socket name")?;
            let path = PathBuf::from(runtime).join(name);
            let stream = UnixStream::connect(&path)?;
            Ok(Connection::from_socket(stream)?)
        } else {
            Ok(Connection::connect_to_env()?)
        }
    }

    fn sample_planes_live(duration_ms: u64) -> Vec<DrmPlaneSnapshot> {
        let Ok(exe) = env::current_exe() else {
            return Vec::new();
        };
        let Some(root) = exe.parent() else {
            return Vec::new();
        };
        let bin = root.join("libexec/odin3-planes");
        if !bin.is_file() {
            return Vec::new();
        }
        let sample_count = (duration_ms / 150).clamp(5, 30);
        let interval_ms = (duration_ms / sample_count).clamp(16, 250);
        let Ok(out) = std::process::Command::new(&bin)
            .arg("--samples")
            .arg(sample_count.to_string())
            .arg("--interval-ms")
            .arg(interval_ms.to_string())
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let Ok(text) = std::str::from_utf8(&out.stdout) else {
            return Vec::new();
        };
        parse_drm_plane_ndjson(text).unwrap_or_default()
    }

    pub(super) fn collect(
        socket: Option<&str>,
        duration_ms: u64,
        hz: u16,
        headless: bool,
    ) -> Result<(PresentationAccumulator, Vec<DrmPlaneSnapshot>)> {
        let conn = connect_wayland(socket)?;
        let (globals, mut queue) = registry_queue_init::<ProbeState>(&conn)?;
        let qh = queue.handle();

        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=5, ())?;
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
        let shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ())?;
        let presentation: wp_presentation::WpPresentation = globals.bind(&qh, 1..=1, ())?;

        let memfd = create_1x1_transparent_memfd()?;
        let pool = shm.create_pool(memfd.as_fd(), 4, &qh, ());
        let buffer = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, &qh, ());

        let surface = compositor.create_surface(&qh, ());
        let empty_region = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty_region));
        empty_region.destroy();

        let layer = shell.get_layer_surface(
            &surface,
            None,
            Layer::Background,
            "aurora-telemetry".to_owned(),
            &qh,
            (),
        );
        layer.set_anchor(Anchor::Top | Anchor::Left);
        layer.set_size(1, 1);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        surface.commit();

        let mut state = ProbeState {
            clock_id: None,
            configured: false,
            closed: false,
            frame_ready: true,
            acc: PresentationAccumulator::new(hz),
        };
        queue.roundtrip(&mut state)?;
        if !state.configured {
            queue.roundtrip(&mut state)?;
        }

        let planes_handle = (!headless).then(|| {
            std::thread::spawn(move || sample_planes_live(duration_ms))
        });

        let deadline = Instant::now() + Duration::from_millis(duration_ms);
        let fallback_interval = Duration::from_micros(1_000_000 / u64::from(hz.max(1)) * 2);
        let mut last_commit = Instant::now() - fallback_interval;

        while Instant::now() < deadline && !state.closed {
            if state.frame_ready || last_commit.elapsed() >= fallback_interval {
                state.frame_ready = false;
                surface.attach(Some(&buffer), 0, 0);
                surface.damage_buffer(0, 0, 1, 1);
                surface.frame(&qh, ());
                presentation.feedback(&surface, &qh, ());
                state.acc.on_submitted();
                surface.commit();
                last_commit = Instant::now();
            }
            queue.dispatch_pending(&mut state)?;
            queue.flush()?;
            if let Some(guard) = queue.prepare_read() {
                let remaining_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(10) as libc::c_int;
                let mut pfd = libc::pollfd {
                    fd: conn.as_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `pfd` points to a single valid `pollfd` struct.
                let rc = unsafe { libc::poll(&mut pfd, 1, remaining_ms.max(1)) };
                if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                    match guard.read() {
                        Ok(_) => {}
                        Err(wayland_client::backend::WaylandError::Io(e))
                            if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => return Err(e.into()),
                    }
                    queue.dispatch_pending(&mut state)?;
                } else {
                    drop(guard);
                }
            }
        }

        // Briefly drain any final in-flight presentation feedback events.
        let drain_until = Instant::now() + Duration::from_millis(40);
        while Instant::now() < drain_until && !state.closed {
            queue.dispatch_pending(&mut state)?;
            let _ = queue.flush();
            if let Some(guard) = queue.prepare_read() {
                let mut pfd = libc::pollfd {
                    fd: conn.as_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `pfd` points to a single valid `pollfd` struct.
                let rc = unsafe { libc::poll(&mut pfd, 1, 5) };
                if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                    let _ = guard.read();
                    let _ = queue.dispatch_pending(&mut state);
                } else {
                    drop(guard);
                    break;
                }
            }
        }

        layer.destroy();
        surface.destroy();
        buffer.destroy();
        pool.destroy();
        let _ = queue.flush();

        let planes = planes_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        Ok((state.acc, planes))
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn report_plan(args: &[impl AsRef<OsStr>]) -> Result<()> {
    let settings = KwinSettings::parse(args)?;
    println!("{}", settings.plan_json());
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn report_telemetry(args: &[impl AsRef<OsStr>]) -> Result<()> {
    let opts = TelemetryCliOptions::parse(args)?;
    let (planes, frames, frame_time_ms, window_ns) = if opts.attach {
        let (acc, live_planes) = live_telemetry::collect(
            opts.wayland_socket.as_deref(),
            opts.duration_ms,
            opts.hz,
            opts.headless,
        )?;
        let planes = if let Some(path) = opts.planes_path {
            parse_drm_plane_ndjson(&fs::read_to_string(path)?)?
        } else {
            live_planes
        };
        let percentiles = FrameTimePercentiles::from_intervals_ns(&acc.intervals_ns);
        let window_ns = acc.window_ns();
        (planes, acc.frames, percentiles, window_ns)
    } else {
        let planes = if let Some(path) = opts.planes_path {
            parse_drm_plane_ndjson(&fs::read_to_string(path)?)?
        } else {
            Vec::new()
        };
        (
            planes,
            FrameCounters::default(),
            FrameTimePercentiles::from_intervals_ns(&[]),
            None,
        )
    };
    let sample_slice = classify_live_plane_samples(&planes, window_ns);
    let (scanout_state, verdict) = TelemetryReport::evaluate_scanout_state(
        !opts.headless,
        &frames,
        &sample_slice,
        u64::from(opts.hz / 4),
    );
    let report = TelemetryReport {
        schema: TELEMETRY_SCHEMA.to_owned(),
        compositor: opts.compositor,
        variant: "stock".to_owned(),
        scope: if opts.headless { "virtual" } else { "panel" }.to_owned(),
        output: if opts.headless {
            VIRTUAL_CONNECTOR
        } else {
            PANEL_CONNECTOR
        }
        .to_owned(),
        output_hz: opts.hz,
        pre_rotated: false,
        direct_scanout_active: scanout_state == DirectScanoutState::DirectScanoutActive,
        scanout_state,
        verdict: verdict.to_owned(),
        frame_time_ms,
        frames,
        metrics: probe_host_metrics(),
        display_flags: DisplayFeatureFlags::default(),
        phases: None,
        planes,
    };
    if let Some(base) = opts.baseline_path {
        let sway_val: Value = serde_json::from_slice(&fs::read(base)?)?;
        let sway_report =
            if sway_val.get("schema").and_then(Value::as_str) == Some(TELEMETRY_SCHEMA) {
                serde_json::from_value::<TelemetryReport>(sway_val)?
            } else {
                TelemetryReport::from_sway_panel_run(&sway_val)?
            };
        let ab = compare_ab(&sway_report, &report);
        println!(
            "{}",
            serde_json::to_string(&json!({ "report": report, "ab": ab }))?
        );
    } else {
        println!("{}", serde_json::to_string(&report)?);
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn probe_host_metrics() -> SystemMetrics {
    let power_watts = fs::read_dir("/sys/class/power_supply")
        .ok()
        .and_then(|entries| {
            for entry in entries.flatten() {
                let dir = entry.path();
                let kind = fs::read_to_string(dir.join("type")).ok();
                if kind.as_deref().map(str::trim) != Some("Battery") {
                    continue;
                }
                let p = fs::read_to_string(dir.join("power_now")).ok();
                let c = fs::read_to_string(dir.join("current_now")).ok();
                let v = fs::read_to_string(dir.join("voltage_now")).ok();
                if let Some(w) = parse_power_supply_watts(p.as_deref(), c.as_deref(), v.as_deref()) {
                    return Some(w);
                }
            }
            None
        });
    let gpu_busy_pct = fs::read_to_string("/sys/class/kgsl/kgsl-3d0/gpu_busy_percentage")
        .ok()
        .and_then(|s| parse_gpu_busy_pct(&s));
    SystemMetrics {
        power_watts,
        cpu_one_core_pct: None,
        gpu_busy_pct,
        compositor_pss_kib: None,
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn run_rollback_cli(args: &[impl AsRef<OsStr>]) -> Result<()> {
    if !args.is_empty() {
        return Err("--odin-kwin-rollback takes no extra arguments".into());
    }
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("no runtime directory")?);
    let marker = runtime.join("aurora-kwin-rollback.json");
    let boot = current_boot_id();
    let outcome = RollbackGuard::inspect_and_reclaim_stale(&marker, &boot, |pid| {
        Path::new("/proc").join(pid.to_string()).exists()
    })?;
    println!("{}", json!({ "rollback": format!("{outcome:?}") }));
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn spawn_with_pdeathsig(cmd: &mut Command) -> io::Result<Child> {
    let parent = std::process::id();
    // SAFETY: single-threaded supervisor invokes only async-signal-safe syscalls.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent as i32 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
    }
    cmd.kill_on_drop(true).spawn()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
async fn stop_child(child: &mut Child) -> io::Result<()> {
    if let Some(pid) = child.id() {
        // SAFETY: direct unreaped child PID cannot be recycled yet.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        match timeout(Duration::from_secs(4), child.wait()).await {
            Ok(res) => {
                res?;
            }
            Err(_) => child.kill().await?,
        }
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn finished(name: &str, status: ExitStatus) -> Result<()> {
    if !status.success() {
        return Err(format!("{name} ended with {status}").into());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
async fn supervise(settings: KwinSettings) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    let exe = env::current_exe()?;
    let root = exe.parent().ok_or("missing application directory")?;
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("no runtime directory")?);
    let rt_meta = fs::symlink_metadata(&runtime)?;
    // SAFETY: geteuid has no preconditions.
    if !runtime.is_absolute()
        || !rt_meta.is_dir()
        || rt_meta.uid() != unsafe { libc::geteuid() }
        || rt_meta.mode() & 0o077 != 0
    {
        return Err("expected a private XDG_RUNTIME_DIR".into());
    }

    let marker_path = runtime.join("aurora-kwin-rollback.json");
    let boot_id = current_boot_id();
    if let StaleRollbackOutcome::ActiveSessionConflict { active_pid } =
        RollbackGuard::inspect_and_reclaim_stale(&marker_path, &boot_id, |pid| {
            Path::new("/proc").join(pid.to_string()).exists()
        })?
    {
        return Err(format!("another Aurora KWin session is active (pid {active_pid})").into());
    }

    let session_dir = runtime.join(format!("aurora-kwin-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&session_dir)?;

    let prev_config = env::var("XDG_CONFIG_HOME").ok();
    let mut rollback = RollbackGuard::arm(
        marker_path,
        RollbackRecord {
            schema: ROLLBACK_SCHEMA.to_owned(),
            pid: std::process::id(),
            boot_id,
            session_dir: session_dir.clone(),
            socket_name: settings.socket_name.clone(),
            previous_xdg_config: prev_config.clone(),
            saved_brightness: None,
            armed: true,
        },
    )?;

    let output_cfg = OutputConfig::from_settings(&settings, None, None)?;
    let output_json = if !settings.headless {
        let user_cfg_dir = prev_config
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
        let existing = user_cfg_dir
            .map(|d| d.join("kwinoutputconfig.json"))
            .filter(|p| p.is_file())
            .and_then(|p| fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        match existing {
            Some(ref val) => output_cfg
                .adapt_existing_kwin_output_json(val)
                .unwrap_or_else(|_| output_cfg.to_kwin_output_json()),
            None => output_cfg.to_kwin_output_json(),
        }
    } else {
        output_cfg.to_kwin_output_json()
    };

    let rules_cfg = KwinRulesConfig::from_settings(&settings);
    fs::write(
        session_dir.join("kwinoutputconfig.json"),
        serde_json::to_vec_pretty(&output_json)?,
    )?;
    fs::write(session_dir.join("kwinrc"), rules_cfg.render_kwinrc())?;
    fs::write(
        session_dir.join("kwinrulesrc"),
        rules_cfg.render_kwinrulesrc(),
    )?;

    let spec = build_kwin_command(
        &settings,
        Path::new(DEFAULT_KWIN_BIN),
        &session_dir,
        &runtime,
        prev_config.as_deref(),
        Some("./launch-aurora"),
    )?;

    let mut term = signal(SignalKind::terminate())?;
    let mut intr = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args).current_dir(root);
    for key in &spec.env_remove {
        cmd.env_remove(key);
    }
    for (k, v) in &spec.env_set {
        cmd.env(k, v);
    }

    let mut kwin = spawn_with_pdeathsig(&mut cmd)?;
    let outcome = tokio::select! {
        status = kwin.wait() => finished("kwin_wayland", status?),
        _ = term.recv() => Ok(()),
        _ = intr.recv() => Ok(()),
        _ = hup.recv() => Ok(()),
    };
    stop_child(&mut kwin).await?;
    rollback.disarm();
    outcome
}

// ============================================================================
// Unit Tests (run on all platforms via `cargo test`)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kwin_saves_game_lsfg_before_isolating_shell_and_preserves_outer_marker() {
        for (outer, inherited, expected) in [
            (None, None, "unset"),
            (None, Some(""), "set:"),
            (None, Some("0"), "set:0"),
            (None, Some("1"), "set:1"),
            (Some("unset"), Some("1"), "unset"),
            (Some("set:0"), Some("1"), "set:0"),
            (Some(""), Some("1"), ""),
        ] {
            let mut env = BTreeMap::new();
            set_kwin_shell_graphics(&mut env, outer.map(OsString::from), inherited.map(OsStr::new));
            assert_eq!(env["DISABLE_LSFG_SGSR"], OsStr::new("1"));
            assert_eq!(env["AURORA_ODIN_GAME_LSFG"], OsStr::new(expected));
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut env = BTreeMap::new();
            set_kwin_shell_graphics(&mut env, None, Some(OsStr::from_bytes(b"\xff")));
            assert_eq!(env["AURORA_ODIN_GAME_LSFG"].as_bytes(), b"set:\xff");
        }
    }

    #[test]
    fn kwin_settings_and_command_builder_enforce_standalone_drm_without_bloat() {
        for bad in [
            vec![],
            vec!["--hdr"],
            vec!["--drm", "--virtual"],
            vec!["--drm", "--socket", "../escape"],
            vec!["--drm", "--socket", "bad/name"],
            vec!["--drm", "--unknown-flag"],
            vec!["--drm", "--socket"],
        ] {
            assert!(KwinSettings::parse(&bad).is_err(), "expected error for {bad:?}");
        }

        let opts = KwinSettings::parse(&["--drm", "--hdr", "--vrr", "--color-pipeline"]).unwrap();
        assert!(!opts.headless);
        assert_eq!(opts.hz, 120);
        assert_eq!(opts.transform, PanelTransform::Clockwise90);
        assert!(opts.direct_scanout);
        assert!(opts.defer_placeholder);

        let spec = build_kwin_command(
            &opts,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/run/user/1000/aurora-kwin-42"),
            Path::new("/run/user/1000"),
            Some("/home/odin/.config"),
            Some("./launch-aurora"),
        )
        .unwrap();

        assert_eq!(spec.program, PathBuf::from("/usr/bin/kwin_wayland"));
        assert!(spec.args.contains(&"--drm".to_owned()));
        assert!(spec.args.contains(&"--xwayland".to_owned()));
        assert!(spec.args.contains(&"--no-lockscreen".to_owned()));
        assert!(spec.args.contains(&"--no-global-shortcuts".to_owned()));
        assert!(spec.args.contains(&"--no-kactivities".to_owned()));
        assert!(spec.args.contains(&"--exit-with-session".to_owned()));
        assert!(spec.args.contains(&"./launch-aurora".to_owned()));
        // Never invoke Gamescope or Plasma shell.
        assert!(!spec.args.iter().any(|a| a.contains("gamescope") || a.contains("plasma")));
        assert_eq!(spec.env_set.get("DISABLE_GAMESCOPE_WSI").and_then(|v| v.to_str()), Some("1"));
        assert_eq!(spec.env_set.get("DISABLE_LSFG_SGSR").and_then(|v| v.to_str()), Some("1"));
        assert_eq!(spec.env_set.get("AURORA_COMPOSITOR").and_then(|v| v.to_str()), Some("kwin"));
        assert_eq!(spec.env_set.get(MENU_CONTROLLER_ENV).and_then(|v| v.to_str()), Some("1"));
        assert_eq!(spec.env_set.get("KWIN_DRM_USE_COLOR_PIPELINE").and_then(|v| v.to_str()), Some("1"));
        assert!(spec.env_remove.contains(&"ENABLE_GAMESCOPE_WSI".to_owned()));
        assert!(spec.env_remove.contains(&"KWIN_DRM_NO_DIRECT_SCANOUT".to_owned()));

        // Explicit opt-out disables the in-game menu controller bridge cleanly.
        let no_menu = KwinSettings::parse(&["--drm", "--no-menu-controller"]).unwrap();
        assert!(!no_menu.menu_controller);
        let nspec = build_kwin_command(
            &no_menu,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/run/user/1000/aurora-kwin-44"),
            Path::new("/run/user/1000"),
            None,
            Some("./launch-aurora"),
        )
        .unwrap();
        assert!(!nspec.env_set.contains_key(MENU_CONTROLLER_ENV));
        assert!(nspec.env_remove.contains(&MENU_CONTROLLER_ENV.to_owned()));

        // Explicitly disabling direct scanout sets KWIN_DRM_NO_DIRECT_SCANOUT=1 for A/B baseline.
        let baseline = KwinSettings::parse(&["--drm", "--no-direct-scanout", "--60hz"]).unwrap();
        let bspec = build_kwin_command(
            &baseline,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/run/user/1000/aurora-kwin-43"),
            Path::new("/run/user/1000"),
            None,
            Some("./launch-aurora"),
        )
        .unwrap();
        assert_eq!(
            bspec.env_set.get("KWIN_DRM_NO_DIRECT_SCANOUT").and_then(|v| v.to_str()),
            Some("1")
        );

        // Virtual probe uses --virtual with 1080x1920 portrait surface and no --xwayland.
        let vopts = KwinSettings::parse(&["--virtual"]).unwrap();
        let vspec = build_kwin_command(
            &vopts,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/tmp/run/aurora-kwin-99"),
            Path::new("/tmp/run"),
            None,
            None,
        )
        .unwrap();
        assert!(vspec.args.contains(&"--virtual".to_owned()));
        assert!(!vspec.args.contains(&"--xwayland".to_owned()));
        assert_eq!(vspec.env_set.get("KWIN_RENDER_NODES").and_then(|v| v.to_str()), Some("/dev/dri/renderD128"));
        assert!(!vspec.env_set.contains_key(MENU_CONTROLLER_ENV));
        assert!(vspec.env_remove.contains(&MENU_CONTROLLER_ENV.to_owned()));
    }

    #[test]
    fn session_isolation_refuses_nesting_and_requires_login_or_sandbox() {
        let drm_ok = KwinSettings::read_with_env(
            &["--drm"],
            |k| (k == "XDG_SESSION_ID").then(|| OsString::from("3")),
            || Ok(false),
        )
        .unwrap();
        assert!(drm_ok.menu_controller);

        let drm_opt_out = KwinSettings::read_with_env(
            &["--drm"],
            |k| match k {
                "XDG_SESSION_ID" => Some(OsString::from("3")),
                MENU_CONTROLLER_ENV => Some(OsString::from("0")),
                _ => None,
            },
            || Ok(false),
        )
        .unwrap();
        assert!(!drm_opt_out.menu_controller);

        // Nested session rejected.
        let nested = KwinSettings::read_with_env(
            &["--drm"],
            |k| match k {
                "XDG_SESSION_ID" => Some(OsString::from("3")),
                "WAYLAND_DISPLAY" => Some(OsString::from("wayland-0")),
                _ => None,
            },
            || Ok(false),
        );
        assert!(nested.is_err());

        // --drm without XDG_SESSION_ID rejected.
        let no_seat = KwinSettings::read_with_env(&["--drm"], |_| None, || Ok(false));
        assert!(no_seat.is_err());

        // --virtual requires AURORA_ISOLATED_PROBE=1 AND render-node sandbox check.
        let virt_no_sandbox = KwinSettings::read_with_env(
            &["--virtual"],
            |k| (k == PROBE_ENV).then(|| OsString::from("1")),
            || Ok(false),
        );
        assert!(virt_no_sandbox.is_err());

        let virt_ok = KwinSettings::read_with_env(
            &["--virtual"],
            |k| (k == PROBE_ENV).then(|| OsString::from("1")),
            || Ok(true),
        );
        assert!(virt_ok.is_ok());
    }

    #[test]
    fn dsi1_rotation_and_output_config_match_odin3_1080x1920_at_120hz_to_1920x1080() {
        let settings = KwinSettings::parse(&["--drm", "--hdr", "--vrr"]).unwrap();
        assert_eq!(settings.transform.sway_degrees(), 90);
        assert_eq!(settings.transform.kwin_name(), "Rotated270");
        assert_eq!(settings.transform.drm_rotation_mask(), DRM_MODE_ROTATE_270);
        assert_eq!(settings.transform.wayland_transform(), 3);
        assert_eq!(settings.transform.logical_size(), (1920, 1080));

        let plan = settings.plan_json();
        assert_eq!(plan["compositor"], "kwin");
        assert_eq!(plan["output"], "DSI-1");
        assert_eq!(plan["mode"], json!([1080, 1920]));
        assert_eq!(plan["logical"], json!([1920, 1080]));
        assert_eq!(plan["hz"], 120);
        assert_eq!(plan["gamescope"], false);
        assert_eq!(plan["plasma_shell"], false);
        assert_eq!(plan["physical"], Value::Null);

        let cfg = OutputConfig::from_settings(&settings, Some(120_000), Some(0.65)).unwrap();
        let doc = cfg.to_kwin_output_json();
        let out = &doc[0]["data"][0];
        assert_eq!(out["connectorName"], "DSI-1");
        assert_eq!(out["mode"]["width"], 1080);
        assert_eq!(out["mode"]["height"], 1920);
        assert_eq!(out["mode"]["refreshRate"], 120_000);
        assert_eq!(out["transform"], "Rotated270");
        assert_eq!(out["scale"], 1.0);
        assert_eq!(out["autoRotation"], "Never");
        assert_eq!(out["vrrPolicy"], "Automatic");
        assert_eq!(out["highDynamicRange"], true);
        assert_eq!(out["brightness"], 0.65);

        // Reverse rotation maps cleanly to Rotated90 / DRM_MODE_ROTATE_90.
        let rev = KwinSettings::parse(&["--drm", "--reverse", "--60hz"]).unwrap();
        let rev_cfg = OutputConfig::from_settings(&rev, None, None).unwrap();
        let rev_out = &rev_cfg.to_kwin_output_json()[0]["data"][0];
        assert_eq!(rev_out["transform"], "Rotated90");
        assert_eq!(rev_out["mode"]["refreshRate"], 60_000);
        assert_eq!(rev.transform.drm_rotation_mask(), DRM_MODE_ROTATE_90);

        // Adapting an existing Plasma KWin 6.8 cvt output config preserves layout while
        // enforcing 1:1 scale, no auto-rotation, and requested timing.
        let plasma_cvt = json!([
            {
                "name": "outputs",
                "data": [{
                    "connectorName": "DSI-1",
                    "scale": 1.35,
                    "autoRotation": "InTabletMode",
                    "transform": "Rotated270",
                    "mode": {
                        "cvt": { "clock": 284000, "hdisplay": 1080, "vdisplay": 1920 },
                        "flags": 1
                    }
                }]
            },
            { "name": "setups", "data": [] }
        ]);
        let adapted = cfg.adapt_existing_kwin_output_json(&plasma_cvt).unwrap();
        let adapted_dsi = &adapted[0]["data"][0];
        assert_eq!(adapted_dsi["scale"], 1.0);
        assert_eq!(adapted_dsi["autoRotation"], "Never");
        assert_eq!(adapted_dsi["mode"]["width"], 1080);
        assert_eq!(adapted_dsi["mode"]["height"], 1920);
        assert_eq!(adapted_dsi["mode"]["refreshRate"], 120_000);

        // Mismatched native millihertz is rejected.
        assert!(OutputConfig::from_settings(&settings, Some(60_000), None).is_err());

        // Virtual 120 Hz emits customModes so VirtualOutput updates its vsync timer.
        let vset = KwinSettings::parse(&["--virtual"]).unwrap();
        let vcfg = OutputConfig::from_settings(&vset, None, None).unwrap();
        let vout = &vcfg.to_kwin_output_json()[0]["data"][0];
        assert_eq!(vout["connectorName"], "Virtual-0");
        assert_eq!(vout["mode"]["flags"], 10);
        assert!(vout["customModes"].is_array());
    }

    #[test]
    fn kwin_rules_and_placeholder_deferral_preserve_game_fullscreen_and_ignore_consoles() {
        let settings = KwinSettings::parse(&["--drm"]).unwrap();
        let rules = KwinRulesConfig::from_settings(&settings);
        let kwinrc = rules.render_kwinrc();
        assert!(kwinrc.contains("blurEnabled=false"));
        assert!(kwinrc.contains("LatencyPolicy=Low"));
        assert!(kwinrc.contains("VirtualKeyboardEnabled=false"));

        let rulesrc = rules.render_kwinrulesrc();
        // Launcher uses Apply Initially (3), never Force (2), so games can take fullscreen.
        assert!(rulesrc.contains("wmclass=SteamInRust"));
        assert!(rulesrc.contains("fullscreenrule=3"));
        assert!(rulesrc.contains("wmclass=conhost.exe|wineconsole.exe"));
        assert!(rulesrc.contains("acceptfocus=false"));
        assert!(rulesrc.contains("[aurora-placeholder-defer]"));
    }

    #[test]
    fn rollback_guard_cleans_up_on_drop_and_reclaims_reboot_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("aurora-kwin-rollback.json");
        let session_dir = tmp.path().join("aurora-kwin-123");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(session_dir.join("kwinoutputconfig.json"), b"{}").unwrap();
        fs::write(session_dir.join("kwinrc"), b"[Compositing]\n").unwrap();
        fs::write(session_dir.join("kwinrulesrc"), b"[General]\n").unwrap();

        {
            let guard = RollbackGuard::arm(
                marker.clone(),
                RollbackRecord {
                    schema: ROLLBACK_SCHEMA.to_owned(),
                    pid: 123,
                    boot_id: "boot-aaa".to_owned(),
                    session_dir: session_dir.clone(),
                    socket_name: "aurora-kwin-0".to_owned(),
                    previous_xdg_config: Some("/home/user/.config".to_owned()),
                    saved_brightness: Some((500, 1000)),
                    armed: true,
                },
            )
            .unwrap();
            assert!(marker.is_file());
            assert_eq!(guard.record().boot_id, "boot-aaa");
        }
        // Drop must disarm and remove both marker and isolated session files.
        assert!(!marker.exists());
        assert!(!session_dir.exists());

        // Simulate a hard power-off / reboot leaving an armed marker from boot-old.
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(session_dir.join("kwinrc"), b"stale").unwrap();
        let stale = RollbackRecord {
            schema: ROLLBACK_SCHEMA.to_owned(),
            pid: 999,
            boot_id: "boot-old".to_owned(),
            session_dir: session_dir.clone(),
            socket_name: "aurora-kwin-0".to_owned(),
            previous_xdg_config: None,
            saved_brightness: None,
            armed: true,
        };
        fs::write(&marker, serde_json::to_vec(&stale).unwrap()).unwrap();

        let outcome =
            RollbackGuard::inspect_and_reclaim_stale(&marker, "boot-new", |_| true).unwrap();
        assert_eq!(outcome, StaleRollbackOutcome::ReclaimedFromPreviousBoot);
        assert!(!marker.exists());
        assert!(!session_dir.exists());

        // Active session on the same boot must be detected and not clobbered.
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(&marker, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert_eq!(
            RollbackGuard::inspect_and_reclaim_stale(&marker, "boot-old", |pid| pid == 999)
                .unwrap(),
            StaleRollbackOutcome::ActiveSessionConflict { active_pid: 999 }
        );
        assert!(marker.exists());

        // Dead session on the same boot is cleanly reclaimed.
        assert_eq!(
            RollbackGuard::inspect_and_reclaim_stale(&marker, "boot-old", |_| false).unwrap(),
            StaleRollbackOutcome::ReclaimedDeadSession { previous_pid: 999 }
        );
        assert!(!marker.exists());
        assert!(!session_dir.exists());
    }

    #[test]
    fn drm_plane_probing_telemetry_json_and_sway_ab_schema_compatibility() {
        // Parse realistic `tools/odin3-planes.c` NDJSON output for 120 Hz hardware-rotated direct scanout.
        let make_plane = |t_ns: u64, fb: u32| -> DrmPlaneSnapshot {
            serde_json::from_value(json!({
                "t_ns": t_ns,
                "plane": 47,
                "type": "primary",
                "crtc": 257,
                "panel_crtc": 257,
                "fb": fb,
                "stable": true,
                "rotation_mask": 8,
                "source_xywh": [0.0, 0.0, 1920.0, 1080.0],
                "origin": [0, 0],
                "destination": [1080, 1920],
                "zpos": 0,
                "alpha": 65535,
                "pixel_blend_mode": 0,
                "buffer": [1920, 1080],
                "fourcc": "AR24",
                "modifier": "0x0500000000000001",
                "qcom_compressed": true
            }))
            .unwrap()
        };

        let samples: Vec<PlaneSampleKind> = [(1_000_000, 301), (1_016_666, 302), (1_033_333, 301)]
            .into_iter()
            .map(|(t, fb)| {
                classify_drm_planes(
                    &[make_plane(t, fb)],
                    [1920, 1080],
                    0,
                    Some([900_000, 2_000_000]),
                )
            })
            .collect();
        assert!(samples
            .iter()
            .all(|s| matches!(s, PlaneSampleKind::RotatedPrimary(_))));

        // Multiple primary planes on the same CRTC must stay ambiguous (never guessed).
        let multi = vec![make_plane(1_000_000, 301), {
            let mut p2 = make_plane(1_000_000, 302);
            p2.plane = 68;
            p2
        }];
        assert_eq!(
            classify_drm_planes(&multi, [1920, 1080], 0, None),
            PlaneSampleKind::MultiplePrimaries
        );

        // Compute nearest-rank percentiles and evaluate direct-scanout state.
        let intervals = vec![8_320_000u64; 148];
        let pcts = FrameTimePercentiles::from_intervals_ns(&intervals);
        assert_eq!(pcts.as_interval_ms_array(), Some([8.32, 8.32, 8.32]));

        let kwin_frames = FrameCounters {
            submitted: 149,
            presented: 149,
            dropped: 0,
            discarded: 0,
            timed_out: 0,
            missed_slots: 0,
            zero_copy: 149,
            hardware: 149,
            vsync: 149,
            long_intervals: 0,
        };
        let (state, verdict) =
            TelemetryReport::evaluate_scanout_state(true, &kwin_frames, &samples, 30);
        assert_eq!(state, DirectScanoutState::DirectScanoutActive);
        assert_eq!(verdict, "primary-consistent");

        let kwin_report = TelemetryReport {
            schema: TELEMETRY_SCHEMA.to_owned(),
            compositor: CompositorKind::Kwin,
            variant: "stock".to_owned(),
            scope: "panel".to_owned(),
            output: PANEL_CONNECTOR.to_owned(),
            output_hz: 120,
            pre_rotated: false,
            scanout_state: state,
            direct_scanout_active: true,
            verdict: verdict.to_owned(),
            frame_time_ms: pcts,
            frames: kwin_frames,
            metrics: SystemMetrics {
                power_watts: parse_power_supply_watts(Some("6420000"), None, None),
                cpu_one_core_pct: Some(2.15),
                gpu_busy_pct: parse_gpu_busy_pct("38 %"),
                compositor_pss_kib: None,
            },
            display_flags: DisplayFeatureFlags {
                hdr_requested: true,
                hdr_active: None,
                hdr_metadata_property: Some(false),
                plane_color_pipeline: Some(true),
                vrr_requested: false,
                vrr_active: Some(false),
                tearing_allowed: false,
            },
            phases: None,
            planes: vec![make_plane(1_000_000, 301)],
        };

        // Round-trip JSON serialization must preserve all schema fields.
        let serialized = serde_json::to_string(&kwin_report).unwrap();
        let roundtrip: TelemetryReport = serde_json::from_str(&serialized).unwrap();
        assert_eq!(roundtrip, kwin_report);
        assert_eq!(roundtrip.metrics.power_watts, Some(6.42));
        assert_eq!(roundtrip.metrics.gpu_busy_pct, Some(38.0));

        // Verify A/B schema compatibility against an exact `docs/odin3-internal-panel.json` Sway run.
        let sway_panel_fixture = json!({
            "compositor": "sway-vk",
            "variant": "on",
            "pre_rotated": false,
            "output_hz": 120,
            "totals": {
                "submitted": 600,
                "presented": 598,
                "discarded": 2,
                "timed_out": 0,
                "missed_slots": 0,
                "zero_copy": 362,
                "vsync": 598,
                "hw_clock": 598,
                "hw_completion": 598
            },
            "phases": {
                "full": {
                    "submitted": 149,
                    "presented": 149,
                    "zero": 149,
                    "longest_zero": 149,
                    "hardware": 149,
                    "long": 0,
                    "interval_ms": [8.322, 8.326, 8.327],
                    "verdict": "primary-consistent",
                    "observations": 4
                },
                "menu": {
                    "submitted": 105,
                    "presented": 105,
                    "zero": 0,
                    "longest_zero": 0,
                    "hardware": 105,
                    "long": 0,
                    "interval_ms": [8.322, 8.326, 8.328],
                    "verdict": "no-zero-copy",
                    "observations": 4
                },
                "resumed": {
                    "submitted": 213,
                    "presented": 213,
                    "zero": 213,
                    "longest_zero": 213,
                    "hardware": 213,
                    "long": 0,
                    "interval_ms": [8.322, 8.326, 8.327],
                    "verdict": "primary-consistent",
                    "observations": 4
                }
            },
            "cpu_one_core_pct": 1.43,
            "pss_kib": [53700, 53700, 53700]
        });

        let sway_report = TelemetryReport::from_sway_panel_run(&sway_panel_fixture).unwrap();
        assert_eq!(sway_report.compositor, CompositorKind::SwayVk);
        assert!(sway_report.direct_scanout_active);
        assert_eq!(sway_report.frames.dropped, 2);
        assert!(sway_report.phases.is_some());

        let ab = compare_ab(&sway_report, &kwin_report);
        assert!(ab.comparable);
        assert_eq!(ab.scanout_parity, ScanoutParity::BothDirect);
        assert_eq!(ab.p99_delta_ms, Some(-0.007));
        assert_eq!(ab.dropped_delta, -2);
        assert_eq!(ab.cpu_delta_pct, Some(0.72));
        assert_eq!(CompositorKind::Kwin.as_str(), "kwin");
        assert_eq!(CompositorKind::SwayVk.as_str(), "sway-vk");

        // Verify NDJSON parser, devfreq GPU busy parser, V*I power parser, and GPU-composited state.
        let ndjson = format!(
            "{}\n\n{}\n",
            serde_json::to_string(&make_plane(1_000_000, 301)).unwrap(),
            serde_json::to_string(&make_plane(1_008_333, 302)).unwrap()
        );
        assert_eq!(parse_drm_plane_ndjson(&ndjson).unwrap().len(), 2);
        assert_eq!(
            parse_power_supply_watts(None, Some("-1500000"), Some("3800000")),
            Some(5.7)
        );
        assert_eq!(parse_gpu_busy_pct("4500 10000"), Some(45.0));

        let composited_frames = FrameCounters {
            submitted: 149,
            presented: 149,
            zero_copy: 0,
            hardware: 149,
            ..Default::default()
        };
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &composited_frames, &samples, 30),
            (DirectScanoutState::GpuComposited, "no-zero-copy")
        );
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(false, &kwin_frames, &samples, 30),
            (DirectScanoutState::Virtual, "virtual")
        );
    }

    #[test]
    fn cli_flag_matrix_covers_timings_rotation_hdr_vrr_tearing_scanout_and_menu_controller() {
        let flags = [
            "--60hz",
            "--120hz",
            "--reverse",
            "--hdr",
            "--vrr",
            "--no-direct-scanout",
            "--allow-tearing",
            "--no-menu-controller",
        ];
        for backend in ["--drm", "--virtual"] {
            for mask in 0u32..(1 << flags.len()) {
                let mut args = vec![backend];
                for (bit, flag) in flags.iter().copied().enumerate() {
                    if mask & (1 << bit) != 0 {
                        args.push(flag);
                    }
                }
                let settings = KwinSettings::parse(&args)
                    .unwrap_or_else(|e| panic!("parse failed for {args:?}: {e}"));
                let headless = backend == "--virtual";
                let expected_hz = if mask & (1 << 1) != 0 {
                    120
                } else if mask & (1 << 0) != 0 {
                    60
                } else {
                    120
                };
                let expected_transform = if mask & (1 << 2) != 0 {
                    PanelTransform::Clockwise270
                } else {
                    PanelTransform::Clockwise90
                };
                let expected_hdr = mask & (1 << 3) != 0;
                let expected_vrr = mask & (1 << 4) != 0;
                let expected_direct = mask & (1 << 5) == 0;
                let expected_tearing = mask & (1 << 6) != 0;
                let expected_menu = !headless && (mask & (1 << 7)) == 0;

                assert_eq!(settings.headless, headless);
                assert_eq!(settings.hz, expected_hz);
                assert_eq!(settings.transform, expected_transform);
                assert_eq!(settings.hdr, expected_hdr);
                assert_eq!(settings.vrr, expected_vrr);
                assert_eq!(settings.direct_scanout, expected_direct);
                assert_eq!(settings.allow_tearing, expected_tearing);
                assert_eq!(settings.menu_controller, expected_menu);
                assert!(settings.defer_placeholder);
                assert!(!settings.color_pipeline);
                assert_eq!(settings.socket_name, DEFAULT_SOCKET_NAME);

                let plan = settings.plan_json();
                assert_eq!(
                    plan["backend"],
                    json!(if headless { "virtual" } else { "drm" })
                );
                assert_eq!(plan["output"], json!(settings.output_name()));
                assert_eq!(plan["hz"], json!(expected_hz));
                assert_eq!(
                    plan["sway_transform"],
                    json!(expected_transform.sway_degrees())
                );
                assert_eq!(
                    plan["kwin_transform"],
                    json!(expected_transform.kwin_name())
                );
                assert_eq!(
                    plan["drm_rotation_mask"],
                    json!(expected_transform.drm_rotation_mask())
                );
                assert_eq!(plan["hdr_requested"], json!(expected_hdr));
                assert_eq!(plan["vrr_requested"], json!(expected_vrr));
                assert_eq!(
                    plan["direct_scanout_requested"],
                    json!(expected_direct)
                );
                assert_eq!(plan["allow_tearing"], json!(expected_tearing));
                assert_eq!(plan["placeholder_deferral"], json!(true));
                assert_eq!(plan["menu_controller"], json!(expected_menu));
                assert_eq!(plan["socket"], json!(DEFAULT_SOCKET_NAME));
                assert_eq!(plan["gamescope"], json!(false));
                assert_eq!(plan["plasma_shell"], json!(false));
                assert_eq!(plan["physical"], Value::Null);

                let cfg = OutputConfig::from_settings(&settings, None, None).unwrap();
                assert_eq!(cfg.hz, expected_hz);
                assert_eq!(cfg.transform, expected_transform);
                assert_eq!(cfg.hdr, expected_hdr);
                assert_eq!(cfg.vrr, expected_vrr);
                assert_eq!(cfg.allow_tearing, expected_tearing);
                let doc = cfg.to_kwin_output_json();
                let out = &doc[0]["data"][0];
                assert_eq!(out["transform"], json!(expected_transform.kwin_name()));
                assert_eq!(out["highDynamicRange"], json!(expected_hdr));
                assert_eq!(out["wideColorGamut"], json!(expected_hdr));
                assert_eq!(
                    out["vrrPolicy"],
                    json!(if expected_vrr { "Automatic" } else { "Never" })
                );
                assert_eq!(out["allowTearing"], json!(expected_tearing));
                // KWin virtual custom modes encode the same exact timing
                // inside basic; DRM connector modes use the flat structure.
                let timing = if headless { &out["mode"]["basic"] } else { &out["mode"] };
                assert_eq!(
                    timing["refreshRate"],
                    json!(u32::from(expected_hz) * 1000)
                );
                if headless {
                    assert_eq!(out["connectorName"], "Virtual-0");
                    assert_eq!(
                        out["mode"]["flags"],
                        json!(if expected_hz == 120 { 10 } else { 1 })
                    );
                    assert_eq!(out["customModes"].is_array(), expected_hz != 60);
                } else {
                    assert_eq!(out["connectorName"], "DSI-1");
                    assert!(out.get("customModes").is_none());
                }
                let rules = KwinRulesConfig::from_settings(&settings);
                assert_eq!(rules.allow_tearing, expected_tearing);
                let expected_tearing_line = format!(
                    "AllowTearing={}",
                    if expected_tearing { "true" } else { "false" }
                );
                assert!(rules.render_kwinrc().contains(expected_tearing_line.as_str()));
            }
        }

        // Last explicit Hz flag wins.
        assert_eq!(
            KwinSettings::parse(&["--drm", "--120hz", "--60hz"])
                .unwrap()
                .hz,
            60
        );
        assert_eq!(
            KwinSettings::parse(&["--drm", "--60hz", "--120hz"])
                .unwrap()
                .hz,
            120
        );
    }

    #[test]
    fn cli_socket_validation_and_command_builder_reject_traversal_and_unsafe_paths() {
        let mut bad_names = vec![
            "",
            ".",
            "..",
            "../escape",
            "a/../b",
            "foo..bar",
            "-leading",
            ".hidden",
            "has space",
            "slash/name",
            "back\\slash",
            "..\\escape",
            "tab\tname",
            "nul\0name",
        ];
        let too_long = "a".repeat(65);
        bad_names.push(&too_long);
        for bad in bad_names {
            assert!(!is_safe_socket_name(bad), "expected unsafe socket {bad:?}");
            let args = ["--drm", "--socket", bad];
            assert!(
                KwinSettings::parse(&args).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        let max_len = "b".repeat(64);
        for good in ["a", "aurora-kwin-0", "A1._-z", max_len.as_str()] {
            assert!(is_safe_socket_name(good), "expected safe socket {good:?}");
            let args = ["--drm", "--socket", good];
            assert_eq!(KwinSettings::parse(&args).unwrap().socket_name, good);
        }
        for bad_args in [
            vec!["--drm", "--socket"],
            vec!["--drm", "--socket", "--hdr"],
            vec!["--virtual", "--socket"],
            vec!["--drm", "--socket", ""],
            vec!["--drm", "--allowed-tearing"],
        ] {
            assert!(
                KwinSettings::parse(&bad_args).is_err(),
                "expected error for {bad_args:?}"
            );
        }

        let all = KwinSettings::parse(&[
            "--drm",
            "--60hz",
            "--reverse",
            "--hdr",
            "--vrr",
            "--no-direct-scanout",
            "--allow-tearing",
            "--no-menu-controller",
            "--socket",
            "aurora-kwin.7-A",
        ])
        .unwrap();
        let spec = build_kwin_command(
            &all,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/run/user/1000/aurora-kwin-55"),
            Path::new("/run/user/1000"),
            Some("/home/odin/.config"),
            Some("./launch-aurora"),
        )
        .unwrap();
        assert_eq!(
            spec.args.iter().filter(|a| a.as_str() == "--socket").count(),
            1
        );
        let socket_idx = spec
            .args
            .iter()
            .position(|a| a.as_str() == "--socket")
            .unwrap();
        assert_eq!(
            spec.args.get(socket_idx + 1).map(String::as_str),
            Some("aurora-kwin.7-A")
        );
        assert!(spec.args.contains(&"--drm".to_owned()));
        assert!(spec.args.contains(&"--xwayland".to_owned()));
        assert!(!spec.args.contains(&"--virtual".to_owned()));
        assert_eq!(
            spec.env_set.get("AURORA_WAYLAND_SESSION").and_then(|v| v.to_str()),
            Some("drm")
        );
        assert_eq!(
            spec.env_set
                .get("KWIN_DRM_NO_DIRECT_SCANOUT")
                .and_then(|v| v.to_str()),
            Some("1")
        );
        assert!(!spec.env_set.contains_key("KWIN_DRM_USE_COLOR_PIPELINE"));
        assert!(!spec.env_set.contains_key(MENU_CONTROLLER_ENV));
        assert!(spec.env_remove.contains(&MENU_CONTROLLER_ENV.to_owned()));
        assert!(spec
            .env_remove
            .contains(&"KWIN_DRM_USE_COLOR_PIPELINE".to_owned()));
        assert!(!spec
            .env_remove
            .contains(&"KWIN_DRM_NO_DIRECT_SCANOUT".to_owned()));

        let defaults = KwinSettings::parse(&["--drm", "--120hz"]).unwrap();
        let dspec = build_kwin_command(
            &defaults,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/run/user/1000/aurora-kwin-56"),
            Path::new("/run/user/1000"),
            None,
            Some("./launch-aurora"),
        )
        .unwrap();
        assert!(!dspec.env_set.contains_key("KWIN_DRM_NO_DIRECT_SCANOUT"));
        assert!(dspec
            .env_remove
            .contains(&"KWIN_DRM_NO_DIRECT_SCANOUT".to_owned()));
        assert_eq!(
            dspec.env_set.get(MENU_CONTROLLER_ENV).and_then(|v| v.to_str()),
            Some("1")
        );
        assert!(!dspec.env_remove.contains(&MENU_CONTROLLER_ENV.to_owned()));

        let mut tampered = defaults.clone();
        tampered.socket_name = "../escape".to_owned();
        assert!(build_kwin_command(
            &tampered,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/run/user/1000/aurora-kwin-56"),
            Path::new("/run/user/1000"),
            None,
            None,
        )
        .is_err());
        let long_runtime = PathBuf::from("/run/user/1000").join("x".repeat(120));
        assert!(build_kwin_command(
            &defaults,
            Path::new(DEFAULT_KWIN_BIN),
            Path::new("/run/user/1000/aurora-kwin-56"),
            &long_runtime,
            None,
            None,
        )
        .is_err());

        let no_defer = KwinSettings::parse(&[
            "--drm",
            "--no-direct-scanout",
            "--allow-tearing",
            "--no-defer-placeholder",
        ])
        .unwrap();
        assert!(!no_defer.defer_placeholder);
        let rules = KwinRulesConfig::from_settings(&no_defer);
        let kwinrc = rules.render_kwinrc();
        assert!(kwinrc.contains("Number=1"));
        assert!(kwinrc.contains("AllowTearing=true"));
        let rulesrc = rules.render_kwinrulesrc();
        assert!(rulesrc.contains("count=2"));
        assert!(!rulesrc.contains("[aurora-placeholder-defer]"));
        let re_defer = KwinSettings::parse(&[
            "--drm",
            "--no-defer-placeholder",
            "--defer-placeholder",
        ])
        .unwrap();
        assert!(re_defer.defer_placeholder);
    }

    fn test_telemetry_report(
        compositor: CompositorKind,
        state: DirectScanoutState,
        p95_ms: Option<f64>,
        p99_ms: Option<f64>,
        power_watts: Option<f64>,
    ) -> TelemetryReport {
        let direct = state == DirectScanoutState::DirectScanoutActive;
        TelemetryReport {
            schema: TELEMETRY_SCHEMA.to_owned(),
            compositor,
            variant: if compositor == CompositorKind::SwayVk {
                "on"
            } else {
                "stock"
            }
            .to_owned(),
            scope: "panel".to_owned(),
            output: PANEL_CONNECTOR.to_owned(),
            output_hz: 120,
            pre_rotated: false,
            scanout_state: state,
            direct_scanout_active: direct,
            verdict: if direct {
                "primary-consistent"
            } else {
                "no-zero-copy"
            }
            .to_owned(),
            frame_time_ms: FrameTimePercentiles {
                p50_ms: p95_ms.or(p99_ms).map(|v| (v - 0.01).max(0.0)),
                p95_ms,
                p99_ms,
                max_ms: p99_ms,
            },
            frames: FrameCounters {
                submitted: 120,
                presented: 120,
                dropped: 0,
                zero_copy: if direct { 120 } else { 0 },
                hardware: 120,
                ..Default::default()
            },
            metrics: SystemMetrics {
                power_watts,
                cpu_one_core_pct: if compositor == CompositorKind::SwayVk {
                    Some(1.2)
                } else {
                    Some(1.5)
                },
                gpu_busy_pct: Some(35.0),
                compositor_pss_kib: Some(52_000),
            },
            display_flags: DisplayFeatureFlags::default(),
            phases: None,
            planes: Vec::new(),
        }
    }

    #[test]
    fn compare_ab_enforces_completeness_and_computes_latency_and_power_deltas() {
        let sway = test_telemetry_report(
            CompositorKind::SwayVk,
            DirectScanoutState::DirectScanoutActive,
            Some(8.40),
            Some(8.50),
            Some(5.0),
        );
        let kwin = test_telemetry_report(
            CompositorKind::Kwin,
            DirectScanoutState::DirectScanoutActive,
            Some(8.30),
            Some(8.60),
            Some(7.0),
        );
        let ab = compare_ab(&sway, &kwin);
        assert!(ab.comparable);
        assert_eq!(ab.scanout_parity, ScanoutParity::BothDirect);
        assert_eq!(ab.baseline_compositor, CompositorKind::SwayVk);
        assert_eq!(ab.candidate_compositor, CompositorKind::Kwin);
        assert_eq!(ab.output_hz, 120);
        assert_eq!(ab.p95_delta_ms, Some(-0.1));
        assert_eq!(ab.p99_delta_ms, Some(0.1));
        assert_eq!(ab.power_delta_watts, Some(2.0));
        assert_eq!(ab.dropped_delta, 0);
        assert_eq!(ab.cpu_delta_pct, Some(0.3));
        assert_eq!(ab.gpu_delta_pct, Some(0.0));

        // Completeness gate: scanout parity reflects direct-scanout evidence.
        let kwin_composited = test_telemetry_report(
            CompositorKind::Kwin,
            DirectScanoutState::GpuComposited,
            Some(7.0),
            Some(7.0),
            Some(2.0),
        );
        assert_eq!(
            compare_ab(&sway, &kwin_composited).scanout_parity,
            ScanoutParity::SwayOnly
        );
        let sway_composited = test_telemetry_report(
            CompositorKind::SwayVk,
            DirectScanoutState::GpuComposited,
            Some(7.0),
            Some(7.0),
            Some(2.0),
        );
        assert_eq!(
            compare_ab(&sway_composited, &kwin).scanout_parity,
            ScanoutParity::KwinOnly
        );
        assert_eq!(
            compare_ab(&sway_composited, &kwin_composited).scanout_parity,
            ScanoutParity::NeitherDirect
        );
        let sway_unconfirmed = test_telemetry_report(
            CompositorKind::SwayVk,
            DirectScanoutState::Unconfirmed,
            Some(7.0),
            Some(7.0),
            Some(2.0),
        );
        let kwin_intermittent = test_telemetry_report(
            CompositorKind::Kwin,
            DirectScanoutState::Intermittent,
            Some(9.0),
            Some(9.0),
            Some(9.0),
        );
        assert_eq!(
            compare_ab(&sway_unconfirmed, &kwin_intermittent).scanout_parity,
            ScanoutParity::Unconfirmed
        );

        // Comparable gate: schema/scope/hz/pre_rotated mismatches fail closed.
        let mut wrong_schema = kwin.clone();
        wrong_schema.schema = "odin3-scanout-ab-v0".to_owned();
        let mut wrong_scope = kwin.clone();
        wrong_scope.scope = "virtual".to_owned();
        let mut wrong_hz = kwin.clone();
        wrong_hz.output_hz = 60;
        let mut wrong_pre_rotated = kwin.clone();
        wrong_pre_rotated.pre_rotated = true;
        for candidate in [wrong_schema, wrong_scope, wrong_hz, wrong_pre_rotated] {
            assert!(!compare_ab(&sway, &candidate).comparable);
        }
    }

    #[test]
    fn malformed_and_partial_ndjson_plane_snapshots_fail_closed_to_unconfirmed() {
        let base_plane = json!({
            "t_ns": 1_000_000,
            "plane": 47,
            "type": "primary",
            "crtc": 257,
            "panel_crtc": 257,
            "fb": 301,
            "stable": true,
            "rotation_mask": 8,
            "source_xywh": [0.0, 0.0, 1920.0, 1080.0],
            "origin": [0, 0],
            "destination": [1080, 1920],
            "zpos": 0,
            "alpha": 65535,
            "pixel_blend_mode": 0,
            "buffer": [1920, 1080],
            "fourcc": "AR24",
            "modifier": "0x0500000000000001",
            "qcom_compressed": true
        });
        let valid_line = base_plane.to_string();
        let ndjson = format!("{valid_line}\n\n   \n{valid_line}\n");
        assert_eq!(parse_drm_plane_ndjson(&ndjson).unwrap().len(), 2);

        let malformed = [
            "{",
            "not-json",
            "[]",
            "\"primary\"",
            "{\"t_ns\":1000}",
            "{\"t_ns\":\"1000\",\"plane\":47,\"type\":\"primary\",\"crtc\":257,\"panel_crtc\":257,\"fb\":301,\"stable\":true,\"rotation_mask\":8,\"source_xywh\":[0,0,1920,1080],\"origin\":[0,0],\"destination\":[1080,1920]}",
            "{\"t_ns\":1000,\"plane\":47,\"type\":\"primary\",\"crtc\":257,\"panel_crtc\":257,\"fb\":301,\"stable\":true,\"rotation_mask\":8,\"source_xywh\":[0,0,1920],\"origin\":[0,0],\"destination\":[1080,1920]}",
        ];
        for bad in malformed {
            assert!(
                parse_drm_plane_ndjson(bad).is_err(),
                "expected parse failure for {bad}"
            );
        }
        assert!(parse_drm_plane_ndjson(&format!("{valid_line}\n{{\"t_ns\":1}}")).is_err());
        assert!(
            parse_drm_plane_ndjson(&format!("{valid_line}\n{valid_line} trailing")).is_err()
        );

        // A row with core fields but missing optional buffer/fourcc parses but fails closed.
        let partial_optional = json!({
            "t_ns": 1_000_000,
            "plane": 47,
            "type": "primary",
            "crtc": 257,
            "panel_crtc": 257,
            "fb": 301,
            "stable": true,
            "rotation_mask": 8,
            "source_xywh": [0.0, 0.0, 1920.0, 1080.0],
            "origin": [0, 0],
            "destination": [1080, 1920]
        });
        let partial_rows = parse_drm_plane_ndjson(&partial_optional.to_string()).unwrap();
        assert_eq!(partial_rows.len(), 1);
        assert!(partial_rows[0].buffer.is_none());
        assert!(partial_rows[0].fourcc.is_none());
        assert_eq!(
            classify_drm_planes(&partial_rows, [1920, 1080], 0, None),
            PlaneSampleKind::Unknown
        );

        let rows = parse_drm_plane_ndjson(&valid_line).unwrap();
        let sample = classify_drm_planes(&rows, [1920, 1080], 0, None);
        assert!(matches!(&sample, PlaneSampleKind::RotatedPrimary(_)));
        assert_eq!(
            classify_drm_planes(&rows, [1920, 1080], 0, Some([2_000_000, 3_000_000])),
            PlaneSampleKind::Unknown
        );
        let mut unstable = rows.clone();
        unstable[0].stable = false;
        assert_eq!(
            classify_drm_planes(&unstable, [1920, 1080], 0, None),
            PlaneSampleKind::Unknown
        );
        let mut duplicate = rows.clone();
        duplicate.push(rows[0].clone());
        assert_eq!(
            classify_drm_planes(&duplicate, [1920, 1080], 0, None),
            PlaneSampleKind::Unknown
        );
        let mut zero_plane = rows.clone();
        zero_plane[0].plane = 0;
        assert_eq!(
            classify_drm_planes(&zero_plane, [1920, 1080], 0, None),
            PlaneSampleKind::Unknown
        );
        let mut wrong_panel = rows.clone();
        wrong_panel[0].panel_crtc = 258;
        assert_eq!(
            classify_drm_planes(&wrong_panel, [1920, 1080], 0, None),
            PlaneSampleKind::Unknown
        );
        let mut wrong_dest = rows.clone();
        wrong_dest[0].destination = [1920, 1080];
        let different = classify_drm_planes(&wrong_dest, [1920, 1080], 0, None);
        assert_eq!(different, PlaneSampleKind::Different);

        let frames = FrameCounters {
            submitted: 149,
            presented: 149,
            zero_copy: 149,
            hardware: 149,
            ..Default::default()
        };
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &frames, &[], 30),
            (DirectScanoutState::Unconfirmed, "insufficient")
        );
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(
                true,
                &frames,
                &[PlaneSampleKind::Unknown],
                30
            ),
            (DirectScanoutState::Unconfirmed, "insufficient")
        );
        // Fewer than three samples, one repeated framebuffer, or mixed partial
        // samples cannot prove direct scanout.
        let repeated = vec![sample.clone(), sample.clone(), sample.clone()];
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &frames, &repeated, 30),
            (DirectScanoutState::Unconfirmed, "insufficient")
        );
        let mut fb302_json = base_plane.clone();
        fb302_json["fb"] = json!(302);
        let fb302_rows = parse_drm_plane_ndjson(&fb302_json.to_string()).unwrap();
        let sample_b = classify_drm_planes(&fb302_rows, [1920, 1080], 0, None);
        let partial_mix = vec![sample.clone(), sample_b.clone(), PlaneSampleKind::Unknown];
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &frames, &partial_mix, 30),
            (DirectScanoutState::Unconfirmed, "insufficient")
        );
        let different_mix = vec![sample.clone(), sample_b.clone(), different];
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &frames, &different_mix, 30),
            (DirectScanoutState::Unconfirmed, "insufficient")
        );
        let mut inconsistent_plane = rows.clone();
        inconsistent_plane[0].plane = 48;
        let sample_other_plane =
            classify_drm_planes(&inconsistent_plane, [1920, 1080], 0, None);
        let inconsistent = vec![sample.clone(), sample_other_plane, sample_b.clone()];
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &frames, &inconsistent, 30),
            (DirectScanoutState::Unconfirmed, "insufficient")
        );

        // Sanity check: complete consistent samples with lossless counters pass,
        // and incomplete hardware counters fail closed again.
        let consistent = vec![sample.clone(), sample_b.clone(), sample.clone()];
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &frames, &consistent, 30),
            (
                DirectScanoutState::DirectScanoutActive,
                "primary-consistent"
            )
        );
        let incomplete_hw = FrameCounters {
            hardware: 148,
            ..frames
        };
        assert_eq!(
            TelemetryReport::evaluate_scanout_state(true, &incomplete_hw, &consistent, 30),
            (DirectScanoutState::Unconfirmed, "insufficient")
        );
    }

    #[test]
    fn telemetry_cli_options_and_presentation_accumulator_work_cross_platform() {
        let opts = TelemetryCliOptions::parse(&[
            "--attach",
            "--duration-ms",
            "3000",
            "--compositor",
            "sway",
            "--120hz",
        ])
        .unwrap();
        assert!(opts.attach);
        assert_eq!(opts.wayland_socket, None);
        assert_eq!(opts.duration_ms, 3000);
        assert_eq!(opts.compositor, CompositorKind::Sway);
        assert_eq!(opts.hz, 120);

        let with_sock = TelemetryCliOptions::parse(&[
            "--attach",
            "wayland-1",
            "--compositor",
            "kwin",
            "--60hz",
        ])
        .unwrap();
        assert_eq!(with_sock.wayland_socket.as_deref(), Some("wayland-1"));
        assert_eq!(with_sock.compositor, CompositorKind::Kwin);
        assert_eq!(with_sock.hz, 60);

        assert!(TelemetryCliOptions::parse(&["--duration-ms", "10"]).is_err());
        assert!(TelemetryCliOptions::parse(&["--compositor", "invalid"]).is_err());

        // Accumulate 180 frames at 120 Hz with all HW + zero-copy flags.
        let mut acc = PresentationAccumulator::new(120);
        let flags = WP_PRESENT_VSYNC | WP_PRESENT_HW_CLOCK | WP_PRESENT_HW_COMPLETION | WP_PRESENT_ZERO_COPY;
        let mut ts = 10_000_000_000u64;
        for _ in 0..180 {
            acc.on_submitted();
            acc.on_presented(ts, flags);
            ts += 8_333_333;
        }
        let pct = FrameTimePercentiles::from_intervals_ns(&acc.intervals_ns);
        assert!(pct.p50_ms.is_some());
        assert!(pct.p95_ms.is_some());
        assert!(pct.p99_ms.is_some());
        assert!(pct.max_ms.is_some());
        assert_eq!(acc.frames.presented, 180);
        assert_eq!(acc.frames.zero_copy, 180);
        assert_eq!(acc.frames.hardware, 180);

        // Multi-sample odin3-planes NDJSON grouping + scaled rotated scanout classification.
        let multi_planes = concat!(
            r#"{"t_ns":10010000000,"sample_ts_ns":10010000000,"plane":47,"type":"primary","crtc":118,"panel_crtc":118,"fb":301,"fb_id":301,"stable":true,"rotation_mask":8,"source_xywh":[0.0,0.0,1280.0,720.0],"origin":[0,0],"destination":[1080,1920],"buffer":[1280,720],"fourcc":"XR24","modifier":"0x0500000000000001","qcom_compressed":true}"#,
            "\n",
            r#"{"t_ns":10026000000,"sample_ts_ns":10026000000,"plane":47,"type":"primary","crtc":118,"panel_crtc":118,"fb":302,"fb_id":302,"stable":true,"rotation_mask":8,"source_xywh":[0.0,0.0,1280.0,720.0],"origin":[0,0],"destination":[1080,1920],"buffer":[1280,720],"fourcc":"XR24","modifier":"0x0500000000000001","qcom_compressed":true}"#,
            "\n",
            r#"{"t_ns":10042000000,"sample_ts_ns":10042000000,"plane":47,"type":"primary","crtc":118,"panel_crtc":118,"fb":301,"fb_id":301,"stable":true,"rotation_mask":8,"source_xywh":[0.0,0.0,1280.0,720.0],"origin":[0,0],"destination":[1080,1920],"buffer":[1280,720],"fourcc":"XR24","modifier":"0x0500000000000001","qcom_compressed":true}"#,
        );
        let parsed = parse_drm_plane_ndjson(multi_planes).unwrap();
        let first = multi_planes.lines().next().unwrap();
        assert_eq!(parsed[0].fb, 301);
        for legacy in [first.replace(r#""fb_id":301,"#, ""), first.replace(r#""fb":301,"#, "")] {
            assert_eq!(parse_drm_plane_ndjson(&legacy).unwrap(), vec![parsed[0].clone()]);
        }
        for bad in [
            first.replace(r#""fb_id":301"#, r#""fb_id":302"#),
            first.replace(r#""fb":301,"fb_id":301,"#, ""),
            first.replace(r#""fb":301"#, r#""fb":null"#),
            first.replace(r#""fb_id":301"#, r#""fb_id":301,"fb_id":301"#),
        ] {
            assert!(parse_drm_plane_ndjson(&bad).is_err(), "ambiguous framebuffer evidence accepted");
        }
        let samples = classify_live_plane_samples(&parsed, acc.window_ns());
        assert_eq!(samples.len(), 3);
        let (state, verdict) =
            TelemetryReport::evaluate_scanout_state(true, &acc.frames, &samples, 30);
        assert_eq!(state, DirectScanoutState::DirectScanoutActive);
        assert_eq!(verdict, "primary-consistent");
    }
}
