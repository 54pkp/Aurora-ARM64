//! A native Wayland viewport is required in the dedicated session. Merely
//! having WAYLAND_DISPLAY in the environment doesn't prove which backend won.
//!
//! All checks in this module are strictly zero-wait and O(1): no sleeps,
//! no subprocess spawns, and no blocking socket or DRM I/O on the critical
//! path to first frame.

use eframe::glow::HasContext as _;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::{OsStr, OsString};

const ODIN_SESSION_ENV: &str = "AURORA_ODIN_SESSION";
const WAYLAND_PROBE_ENV: &str = "AURORA_WAYLAND_PROBE";
const WAYLAND_DISPLAY_ENV: &str = "WAYLAND_DISPLAY";
const COMPOSITOR_ENV: &str = "AURORA_COMPOSITOR";
const WAYLAND_SESSION_ENV: &str = "AURORA_WAYLAND_SESSION";
const SWAY_RENDERER_ENV: &str = "AURORA_SWAY_RENDERER";
const WLR_RENDERER_ENV: &str = "WLR_RENDERER";

// Emitted only before SteamApp, its controller worker or a game can exist.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) const VIEWPORT_NOT_READY_EXIT: i32 = 76;

const NATIVE_WAYLAND_REQUIRED_ERR: &str = "Aurora requires a native Wayland window in this session";

/// launch-aurora consumes the compositor role before exec. Infer the panel
/// session from its remaining markers; never export a role into game children.
fn drm_session_from(
    mode: Option<&OsStr>, odin: Option<&OsStr>, probe: Option<&OsStr>, display: Option<&OsStr>,
) -> bool {
    mode == Some(OsStr::new("drm"))
        || (odin == Some(OsStr::new("1")) && probe != Some(OsStr::new("1"))
            && display.is_some_and(|name| !name.is_empty()))
}

pub(crate) fn is_drm_session() -> bool {
    if ["AURORA_DESKTOP_FALLBACK_ACTIVE", "AURORA_ISOLATED_PROBE"].iter().any(|key|
        std::env::var_os(key).as_deref() == Some(OsStr::new("1"))) { return false; }
    drm_session_from(
        std::env::var_os(WAYLAND_SESSION_ENV).as_deref(),
        std::env::var_os(ODIN_SESSION_ENV).as_deref(),
        std::env::var_os(WAYLAND_PROBE_ENV).as_deref(),
        std::env::var_os(WAYLAND_DISPLAY_ENV).as_deref(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WindowBackend {
    Wayland,
    Xlib,
    Xcb,
    Win32,
    Other(&'static str),
    Unavailable(String),
}

impl WindowBackend {
    fn label(&self) -> &str {
        match self {
            Self::Wayland => "wayland",
            Self::Xlib => "xlib",
            Self::Xcb => "xcb",
            Self::Win32 => "win32",
            Self::Other(name) => name,
            Self::Unavailable(_) => "unavailable",
        }
    }

    fn error_detail(&self) -> Option<&str> {
        match self {
            Self::Unavailable(detail) => Some(detail.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CompositorKind {
    Sway,
    SwayVulkan,
    Kwin,
    Other(String),
    Unknown,
}

impl CompositorKind {
    fn from_env(compositor: Option<&str>, sway_renderer: Option<&str>, wlr_renderer: Option<&str>) -> Self {
        match compositor.map(str::trim).filter(|s| !s.is_empty()) {
            Some(c) if c.eq_ignore_ascii_case("sway-vk") => Self::SwayVulkan,
            Some(c) if c.eq_ignore_ascii_case("sway") => {
                if is_vulkan_renderer(sway_renderer) || is_vulkan_renderer(wlr_renderer) {
                    Self::SwayVulkan
                } else {
                    Self::Sway
                }
            }
            Some(c) if c.eq_ignore_ascii_case("kwin") => Self::Kwin,
            Some(other) => Self::Other(other.to_owned()),
            None => Self::Unknown,
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Sway => "sway",
            Self::SwayVulkan => "sway-vk",
            Self::Kwin => "kwin",
            Self::Other(name) => name.as_str(),
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RendererHealth {
    Hardware(String),
    VulkanBacked(String),
    SoftwareFallback(String),
    Unavailable,
}

impl RendererHealth {
    fn summary(&self) -> &str {
        match self {
            Self::Hardware(name) | Self::VulkanBacked(name) | Self::SoftwareFallback(name) => name.as_str(),
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SessionEnv {
    odin_session: Option<OsString>,
    wayland_display: Option<OsString>,
    compositor: Option<String>,
    wayland_session_mode: Option<String>,
    wayland_probe: Option<OsString>,
    sway_renderer: Option<String>,
    wlr_renderer: Option<String>,
}

impl SessionEnv {
    #[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
    fn is_active_env() -> bool {
        std::env::var_os(ODIN_SESSION_ENV).as_deref() == Some(OsStr::new("1"))
    }

    #[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
    fn from_env() -> Self {
        Self {
            odin_session: std::env::var_os(ODIN_SESSION_ENV),
            wayland_display: std::env::var_os(WAYLAND_DISPLAY_ENV),
            compositor: std::env::var(COMPOSITOR_ENV).ok(),
            wayland_session_mode: std::env::var(WAYLAND_SESSION_ENV).ok(),
            wayland_probe: std::env::var_os(WAYLAND_PROBE_ENV),
            sway_renderer: std::env::var(SWAY_RENDERER_ENV).ok(),
            wlr_renderer: std::env::var(WLR_RENDERER_ENV).ok(),
        }
    }

    fn is_active(&self) -> bool {
        self.odin_session.as_deref() == Some(OsStr::new("1"))
    }

    fn is_probe_mode(&self) -> bool {
        self.wayland_session_mode.as_deref().map(str::trim).is_some_and(|m| m.eq_ignore_ascii_case("probe"))
            || (self.wayland_session_mode.as_deref() != Some("drm")
                && self.wayland_probe.as_deref() == Some(OsStr::new("1")))
    }

    fn wayland_display_label(&self) -> Option<&str> {
        self.wayland_display
            .as_deref()
            .and_then(OsStr::to_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionProbeReport {
    active: bool,
    compositor: CompositorKind,
    wayland_display: Option<String>,
    session_mode: String,
    vulkan_expected: bool,
    renderer: RendererHealth,
    warnings: Vec<String>,
}

/// Select a real, lit scanout reported by Sway, preferring the Odin panel.
/// Called only by the DRM supervisor before launching Aurora, never from
/// the viewport/first-frame path. Missing fields must not imply success.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn lit_drm_output(outputs: &serde_json::Value) -> Option<&str> {
    let mut ready = outputs.as_array()?.iter().filter_map(|o| {
        let name = o.get("name")?.as_str()?;
        (o.get("active")?.as_bool()? && o.get("power")?.as_bool()?
            && o["current_mode"]["width"].as_u64().is_some_and(|n| n > 0)
            && o["current_mode"]["height"].as_u64().is_some_and(|n| n > 0)
            && !name.is_empty()).then_some(name)
    });
    ready.clone().find(|&name| name == "DSI-1").or_else(|| ready.next())
}

// Only the verified native launcher installs this hook. The IPC listener normally
// restores Home; this last-chance wake is bounded and never forces focus through
// the desktop window manager. A new game cancels a pending restore.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct ManagedHome {
    ctx: egui::Context,
    target: (String, u32),
    epoch: std::sync::atomic::AtomicU64,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static MANAGED_HOME: std::sync::OnceLock<ManagedHome> = std::sync::OnceLock::new();

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn game_focus_transition(return_home: bool) {
    transition_home(return_home, None, None);
}

// Only a matched GameStopped gets the additional workspace-focus recovery.
// A shortcut exit (or a mere UI dismissal) cannot authorize it.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn stopped_game_home_return(app_id: u32) {
    transition_home(true, Some(app_id), None);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn shortcut_handoff(app: u32, child: u32) {
    transition_home(false, None, Some((app, child)));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn transition_home(return_home: bool, stopped: Option<u32>, shortcut: Option<(u32,u32)>) {
    use std::sync::atomic::Ordering;
    let Some(home) = MANAGED_HOME.get() else { return };
    let generation = home.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    if !return_home && shortcut.is_none() { return; }
    if return_home { home.ctx.request_repaint_of(egui::ViewportId::ROOT); }
    // Keep socket waits off the UI thread; nothing survives the bounded attempt.
    let _ = std::thread::Builder::new().name("odin-home-return".into()).spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        let current = || home.epoch.load(Ordering::Acquire) == generation;
        if let Some((app, child)) = shortcut {
            rt.block_on(crate::odin_sway::settle_shortcut_handoff(&home.target, &current, app, child));
            return;
        }
        rt.block_on(crate::odin_sway::settle_home_return(&home.target, &current, stopped));
        if current() { home.ctx.request_repaint_of(egui::ViewportId::ROOT); }
    });
}

// A native Wayland window is necessary but not sufficient: both Plasma and Sway
// provide one. Only the stand-alone supervisor exports its verified child PID.
fn expected_sway_peer(
    compositor: Option<&str>, pid: Option<&str>, managed: bool, fallback: bool, probe: bool,
) -> std::io::Result<Option<u32>> {
    if fallback {
        return Err(std::io::Error::other("desktop fallback owns this seat; refusing dedicated viewport"));
    }
    if probe || !matches!(compositor, Some("sway" | "sway-vk")) {
        return Ok(None);
    }
    if pid.is_none() && !managed { return Ok(None); } // Legacy unsupervised window.
    pid.and_then(|v| v.parse::<i32>().ok()).filter(|&v| v > 0)
        .map(|v| Some(v as u32))
        .ok_or_else(|| std::io::Error::other("managed Sway viewport has no valid supervisor PID"))
}

fn peer_matches(expected: u32, effective_uid: u32, observed: Option<(u32, u32)>) -> bool {
    expected != 0 && observed == Some((expected, effective_uid))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn verify_window_peer(cc: &eframe::CreationContext<'_>, expected: u32) -> std::io::Result<()> {
    use raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
    use std::os::fd::AsRawFd as _;
    let RawDisplayHandle::Wayland(handle) = cc.display_handle().map_err(|e| std::io::Error::other(e.to_string()))?.as_raw() else {
        return Err(std::io::Error::other("managed Sway viewport has no Wayland display"));
    };
    // SAFETY: winit owns this borrowed wl_display for the entire call. No
    // dispatch, roundtrip, new socket, fallback to an ambient path or fd close.
    let backend = unsafe { wayland_backend::client::Backend::from_foreign_display(handle.display.as_ptr().cast()) };
    let fd = backend.poll_fd().as_raw_fd();
    let mut cred = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: kernel writes at most len bytes into this correctly sized value.
    let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED,
        cred.as_mut_ptr().cast(), &mut len) };
    if rc != 0 { return Err(std::io::Error::last_os_error()); }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(std::io::Error::other("incomplete Wayland peer credentials"));
    }
    // SAFETY: success and exact size were checked. geteuid has no preconditions.
    let cred = unsafe { cred.assume_init() };
    let uid = unsafe { libc::geteuid() };
    if !peer_matches(expected, uid, u32::try_from(cred.pid).ok().map(|pid| (pid, cred.uid))) {
        return Err(std::io::Error::other("viewport belongs to a different compositor; leaving seat untouched"));
    }
    tracing::info!(compositor_pid = expected, "managed Sway viewport peer verified");
    Ok(())
}

// Distinguish the daemon's actual unique bus owner / intercept state from an
// exclusive physical controller holder, which these observations cannot prove.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn sample_controller_handoff(rt: &tokio::runtime::Runtime, phase: &'static str) {
    if !is_drm_session() || std::env::var_os("AURORA_SESSION_HANDOFF").is_none() { return; }
    rt.spawn(async move {
        use zbus::{Connection, Proxy, proxy::{CacheProperties, MethodFlags}, zvariant::OwnedValue};
        const BUS: &str = "org.shadowblip.InputPlumber";
        const DEVICE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
        const IFACE: &str = "org.shadowblip.Input.CompositeDevice";
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let bus = Connection::system().await.ok()?;
            let dbus = zbus::proxy::Builder::<Proxy>::new(&bus)
                .destination("org.freedesktop.DBus").ok()?.path("/org/freedesktop/DBus").ok()?
                .interface("org.freedesktop.DBus").ok()?.cache_properties(CacheProperties::No).build().await.ok()?;
            let flags = MethodFlags::NoAutoStart;
            let owner: String = dbus.call_with_flags("GetNameOwner", flags.into(), &(BUS,)).await.ok()??;
            if !owner.starts_with(':') { return None; }
            let props = zbus::proxy::Builder::<Proxy>::new(&bus).destination(owner.as_str()).ok()?
                .path(DEVICE).ok()?.interface("org.freedesktop.DBus.Properties").ok()?
                .cache_properties(CacheProperties::No).build().await.ok()?;
            let mode: OwnedValue = props.call_with_flags("Get", flags.into(), &(IFACE, "InterceptMode")).await.ok()??;
            let mode = u32::try_from(mode).ok()?;
            let still_owner: String = dbus.call_with_flags("GetNameOwner", flags.into(), &(BUS,)).await.ok()??;
            (owner == still_owner).then_some((still_owner, mode))
        }).await.ok().flatten();
        match result {
            Some((owner, mode)) => tracing::info!(phase, daemon_owner = %owner, intercept_mode = mode,
                "InputPlumber handoff sample; exclusive pad holder unverified"),
            None => tracing::warn!(phase, "InputPlumber owner/intercept unknown (absent, changed, denied or timed out); controller untouched"),
        }
    });
}

fn is_vulkan_renderer(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("vulkan"))
}

fn classify_window_handle(
    handle: Result<RawWindowHandle, raw_window_handle::HandleError>,
) -> WindowBackend {
    match handle {
        Ok(RawWindowHandle::Wayland(_)) => WindowBackend::Wayland,
        Ok(RawWindowHandle::Xlib(_)) => WindowBackend::Xlib,
        Ok(RawWindowHandle::Xcb(_)) => WindowBackend::Xcb,
        Ok(RawWindowHandle::Win32(_)) => WindowBackend::Win32,
        Ok(_) => WindowBackend::Other("non-wayland"),
        Err(err) => WindowBackend::Unavailable(err.to_string()),
    }
}

fn classify_gl_renderer(renderer: Option<&str>) -> RendererHealth {
    let Some(name) = renderer.map(str::trim).filter(|s| !s.is_empty()) else {
        return RendererHealth::Unavailable;
    };
    let lower = name.to_ascii_lowercase();
    if lower.contains("llvmpipe")
        || lower.contains("softpipe")
        || lower.contains("swrast")
        || lower.contains("swiftshader")
    {
        return RendererHealth::SoftwareFallback(name.to_owned());
    }
    if lower.contains("zink") || lower.contains("vulkan") || lower.contains("turnip") {
        return RendererHealth::VulkanBacked(name.to_owned());
    }
    RendererHealth::Hardware(name.to_owned())
}

fn evaluate_session(
    env: &SessionEnv,
    backend: WindowBackend,
    gl_renderer: Option<&str>,
) -> Result<SessionProbeReport, std::io::Error> {
    if !env.is_active() {
        return Ok(SessionProbeReport {
            active: false,
            compositor: CompositorKind::Unknown,
            wayland_display: None,
            session_mode: String::new(),
            vulkan_expected: false,
            renderer: RendererHealth::Unavailable,
            warnings: Vec::new(),
        });
    }

    if backend != WindowBackend::Wayland {
        return Err(std::io::Error::other(NATIVE_WAYLAND_REQUIRED_ERR));
    }

    let compositor = CompositorKind::from_env(
        env.compositor.as_deref(),
        env.sway_renderer.as_deref(),
        env.wlr_renderer.as_deref(),
    );
    let vulkan_expected = matches!(compositor, CompositorKind::SwayVulkan)
        || is_vulkan_renderer(env.sway_renderer.as_deref())
        || is_vulkan_renderer(env.wlr_renderer.as_deref());
    let wayland_display = env.wayland_display_label().map(str::to_owned);
    let session_mode = env
        .wayland_session_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if env.is_probe_mode() {
                "probe"
            } else if drm_session_from(None, env.odin_session.as_deref(), env.wayland_probe.as_deref(), env.wayland_display.as_deref()) {
                "drm"
            } else {
                "unknown"
            }
        })
        .to_owned();
    let renderer = classify_gl_renderer(gl_renderer);

    let mut warnings = Vec::new();
    if wayland_display.is_none() {
        warnings.push("WAYLAND_DISPLAY is unset despite active Wayland window handle".to_owned());
    }
    if matches!(renderer, RendererHealth::SoftwareFallback(_)) && !env.is_probe_mode() {
        warnings.push(format!(
            "software GL renderer detected in dedicated session ({})",
            renderer.summary()
        ));
    }
    if vulkan_expected && matches!(renderer, RendererHealth::SoftwareFallback(_)) {
        warnings.push("compositor Vulkan renderer active while client fell back to software GL".to_owned());
    }

    Ok(SessionProbeReport {
        active: true,
        compositor,
        wayland_display,
        session_mode,
        vulkan_expected,
        renderer,
        warnings,
    })
}

#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
pub(super) fn verify_window(cc: &eframe::CreationContext<'_>) -> Result<(), std::io::Error> {
    if !SessionEnv::is_active_env() {
        return Ok(());
    }

    let raw = cc.window_handle().map(|h| h.as_raw());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let temporarily_unavailable = matches!(&raw, Err(raw_window_handle::HandleError::Unavailable));
    let backend = classify_window_handle(raw);
    let backend_label = backend.label().to_owned();
    let backend_detail = backend.error_detail().map(str::to_owned);
    let gl_renderer = cc.gl.as_deref().map(|gl| {
        // SAFETY: `cc.gl` is the current GL context initialized by eframe on this thread.
        unsafe { gl.get_parameter_string(eframe::glow::RENDERER) }
    });
    let env = SessionEnv::from_env();

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(expected) = expected_sway_peer(
        env.compositor.as_deref(), std::env::var("AURORA_SWAY_PID").ok().as_deref(),
        std::env::var_os("AURORA_SESSION_HANDOFF").is_some(),
        std::env::var_os("AURORA_DESKTOP_FALLBACK_ACTIVE").as_deref() == Some(OsStr::new("1")),
        env.is_probe_mode(),
    )? {
        verify_window_peer(cc, expected)?;
        if temporarily_unavailable && is_drm_session() {
            // Only a transient missing *window* on this verified display permits
            // a cold retry. Wrong peers/backends and ordinary exits fail closed.
            eprintln!("Aurora: verified Sway display has no native window yet");
            std::process::exit(VIEWPORT_NOT_READY_EXIT);
        }
        if backend == WindowBackend::Wayland && is_drm_session()
            && let Ok(path) = std::env::var("SWAYSOCK")
            && std::path::Path::new(&path).is_absolute()
        {
            let _ = MANAGED_HOME.set(ManagedHome {
                ctx: cc.egui_ctx.clone(),
                target: (path, expected),
                epoch: std::sync::atomic::AtomicU64::new(0),
            });
        }
    }

    let report = match evaluate_session(&env, backend, gl_renderer.as_deref()) {
        Ok(report) => report,
        Err(err) => {
            tracing::error!(
                backend = %backend_label,
                backend_detail = ?backend_detail,
                wayland_display = ?env.wayland_display_label(),
                compositor = ?env.compositor,
                "Odin session viewport verification failed: {err}"
            );
            return Err(err);
        }
    };

    if report.active {
        tracing::info!(
            compositor = report.compositor.as_str(),
            session_mode = %report.session_mode,
            wayland_display = report.wayland_display.as_deref().unwrap_or("<unset>"),
            vulkan_expected = report.vulkan_expected,
            gl_renderer = report.renderer.summary(),
            "Odin native Wayland viewport confirmed"
        );
        for warning in &report.warnings {
            tracing::warn!(compositor = report.compositor.as_str(), "Odin session probe: {warning}");
        }
        eprintln!("Aurora: native Wayland viewport confirmed");
    }
    Ok(())
}

// Keep the *same* isolated updater fixture under desktop-host test builds as
// under the ARM64 module; no updater implementation is selected in production.
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
#[path = "odin_updater.rs"]
mod manual_updater_host_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{WaylandWindowHandle, XlibWindowHandle};
    use std::ptr::NonNull;


    #[test]
    fn managed_sway_peer_cannot_be_claimed_by_plasma_or_a_foreign_user() {
        assert_eq!(expected_sway_peer(Some("sway"), Some("41"), true, false, false).unwrap(), Some(41));
        assert!(peer_matches(41, 1000, Some((41, 1000))));
        for other in [None, Some((42, 1000)), Some((41, 1001))] {
            assert!(!peer_matches(41, 1000, other));
        }
        for pid in [None, Some("0"), Some("-1"), Some("not-a-pid")] {
            assert!(expected_sway_peer(Some("sway-vk"), pid, true, false, false).is_err());
        }
        assert!(expected_sway_peer(Some("sway"), Some("41"), true, true, false).is_err());
        assert_eq!(expected_sway_peer(Some("kwin"), None, true, false, false).unwrap(), None);
        assert_eq!(expected_sway_peer(Some("sway"), None, true, false, true).unwrap(), None);
    }

    fn wayland_raw_handle() -> RawWindowHandle {
        RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::<std::ffi::c_void>::dangling()))
    }

    fn xlib_raw_handle() -> RawWindowHandle {
        RawWindowHandle::Xlib(XlibWindowHandle::new(1))
    }

    fn active_env() -> SessionEnv {
        SessionEnv {
            odin_session: Some(OsString::from("1")),
            wayland_display: Some(OsString::from("wayland-0")),
            compositor: Some("sway-vk".to_owned()),
            wayland_session_mode: Some("drm".to_owned()),
            wayland_probe: None,
            sway_renderer: Some("vulkan".to_owned()),
            wlr_renderer: Some("vulkan".to_owned()),
        }
    }

    #[test]
    fn drm_session_matrix_includes_unset_empty_probe_and_legacy_roles() {
        // No process environment mutation: safe with parallel desktop tests.
        for mode in [None, Some(""), Some("probe"), Some("drm")] {
            for odin in [None, Some(""), Some("0"), Some("1")] {
                for probe in [None, Some(""), Some("0"), Some("1")] {
                    for display in [None, Some(""), Some("wayland-0")] {
                        let actual = drm_session_from(mode.map(OsStr::new), odin.map(OsStr::new),
                            probe.map(OsStr::new), display.map(OsStr::new));
                        let expected = mode == Some("drm") || (odin == Some("1")
                            && probe != Some("1") && display == Some("wayland-0"));
                        assert_eq!(actual, expected, "{mode:?} {odin:?} {probe:?} {display:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn launcher_consumed_role_still_reports_real_panel_and_probe_distinctly() {
        let mut env = active_env();
        env.wayland_session_mode = None;
        let panel = evaluate_session(&env, WindowBackend::Wayland, Some("Adreno")).unwrap();
        assert_eq!(panel.session_mode, "drm");
        env.wayland_probe = Some("1".into());
        let probe = evaluate_session(&env, WindowBackend::Wayland, Some("Adreno")).unwrap();
        assert_eq!(probe.session_mode, "probe");
    }

    #[test]
    fn a05_02_requires_power_and_mode_and_prefers_the_internal_panel() {
        use serde_json::json;
        let external = json!({"name":"DP-1","active":true,"power":true,"current_mode":{"width":1920,"height":1080}});
        let panel = json!({"name":"DSI-1","active":true,"power":true,"current_mode":{"width":1080,"height":1920}});
        assert_eq!(lit_drm_output(&json!([external, panel])), Some("DSI-1"));
        for dark in [
            json!({"name":"DSI-1","active":true,"power":false,"current_mode":{}}),
            json!({"name":"DSI-1","active":true,"power":true,"current_mode":null}),
            json!({"name":"DSI-1","active":true,"power":true,"current_mode":{}}),
            json!({"name":"DSI-1","active":true,"power":true,"current_mode":{"width":1080,"height":0}}),
            json!({"name":"DSI-1","active":false,"power":true,"current_mode":{}}),
            json!({"name":"DSI-1","active":true,"current_mode":{}}),
        ] {
            assert_eq!(lit_drm_output(&json!([dark])), None);
            assert_eq!(lit_drm_output(&json!([dark, external])), Some("DP-1"));
        }
    }

    #[test]
    fn inactive_session_skips_verification_without_error() {
        let env = SessionEnv::default();
        let report = evaluate_session(&env, WindowBackend::Xlib, None).expect("inactive session passes");
        assert!(!report.active);
        assert!(report.warnings.is_empty());

        let env_zero = SessionEnv {
            odin_session: Some(OsString::from("0")),
            ..SessionEnv::default()
        };
        let report_zero = evaluate_session(&env_zero, WindowBackend::Xlib, None).expect("non-1 session passes");
        assert!(!report_zero.active);
    }

    #[test]
    fn active_session_rejects_non_wayland_backends() {
        let env = active_env();
        let xlib_backend = classify_window_handle(Ok(xlib_raw_handle()));
        assert_eq!(xlib_backend, WindowBackend::Xlib);

        let err = evaluate_session(&env, xlib_backend, Some("FD750")).unwrap_err();
        assert_eq!(err.to_string(), NATIVE_WAYLAND_REQUIRED_ERR);

        let unavail_backend = WindowBackend::Unavailable("handle unavailable".to_owned());
        assert_eq!(unavail_backend.label(), "unavailable");
        assert_eq!(unavail_backend.error_detail(), Some("handle unavailable"));
        let unavail_err = evaluate_session(&env, unavail_backend, Some("FD750")).unwrap_err();
        assert_eq!(unavail_err.to_string(), NATIVE_WAYLAND_REQUIRED_ERR);
    }

    #[test]
    fn active_session_confirms_wayland_and_vulkan_compositor() {
        let env = active_env();
        let backend = classify_window_handle(Ok(wayland_raw_handle()));
        assert_eq!(backend, WindowBackend::Wayland);

        let report = evaluate_session(&env, backend, Some("zink Vulkan 1.3(Turnip Adreno (TM) 750)"))
            .expect("native wayland succeeds");
        assert!(report.active);
        assert_eq!(report.compositor, CompositorKind::SwayVulkan);
        assert!(report.vulkan_expected);
        assert_eq!(report.wayland_display.as_deref(), Some("wayland-0"));
        assert_eq!(report.session_mode, "drm");
        assert!(matches!(report.renderer, RendererHealth::VulkanBacked(_)));
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn kwin_and_hardware_gl_produce_clean_report() {
        let env = SessionEnv {
            odin_session: Some(OsString::from("1")),
            wayland_display: Some(OsString::from("aurora-kwin-0")),
            compositor: Some("kwin".to_owned()),
            wayland_session_mode: Some("drm".to_owned()),
            wayland_probe: None,
            sway_renderer: None,
            wlr_renderer: None,
        };
        let report = evaluate_session(&env, WindowBackend::Wayland, Some("FD750"))
            .expect("kwin wayland succeeds");
        assert_eq!(report.compositor, CompositorKind::Kwin);
        assert!(!report.vulkan_expected);
        assert!(matches!(report.renderer, RendererHealth::Hardware(_)));
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn software_renderer_warns_in_drm_mode_but_stays_quiet_in_probe_mode() {
        let drm_env = active_env();
        let drm_report = evaluate_session(&drm_env, WindowBackend::Wayland, Some("llvmpipe (LLVM 19.1)"))
            .expect("drm session with wayland still passes with diagnostic warning");
        assert!(matches!(drm_report.renderer, RendererHealth::SoftwareFallback(_)));
        assert!(drm_report.warnings.iter().any(|w| w.contains("software GL renderer")));
        assert!(drm_report.warnings.iter().any(|w| w.contains("compositor Vulkan renderer")));

        let probe_env = SessionEnv {
            odin_session: Some(OsString::from("1")),
            wayland_display: Some(OsString::from("wayland-1")),
            compositor: Some("sway".to_owned()),
            wayland_session_mode: Some("probe".to_owned()),
            wayland_probe: None,
            sway_renderer: Some("gles2".to_owned()),
            wlr_renderer: None,
        };
        let probe_report = evaluate_session(&probe_env, WindowBackend::Wayland, Some("llvmpipe"))
            .expect("probe session passes");
        assert!(probe_report.warnings.is_empty());
    }

    #[test]
    fn missing_wayland_display_emits_non_fatal_warning() {
        let env = SessionEnv {
            odin_session: Some(OsString::from("1")),
            wayland_display: None,
            compositor: Some("sway".to_owned()),
            wayland_session_mode: Some("drm".to_owned()),
            wayland_probe: None,
            sway_renderer: Some("gles2".to_owned()),
            wlr_renderer: None,
        };
        let report = evaluate_session(&env, WindowBackend::Wayland, Some("Freedreno")).unwrap();
        assert_eq!(report.wayland_display, None);
        assert!(report.warnings.iter().any(|w| w.contains("WAYLAND_DISPLAY")));
    }

    #[test]
    fn classify_gl_renderer_handles_edge_cases() {
        assert_eq!(classify_gl_renderer(None), RendererHealth::Unavailable);
        assert_eq!(classify_gl_renderer(Some("   ")), RendererHealth::Unavailable);
        assert!(matches!(
            classify_gl_renderer(Some("SwiftShader")),
            RendererHealth::SoftwareFallback(_)
        ));
        assert!(matches!(
            classify_gl_renderer(Some("Turnip Adreno")),
            RendererHealth::VulkanBacked(_)
        ));
        assert!(matches!(
            classify_gl_renderer(Some("Adreno 750")),
            RendererHealth::Hardware(_)
        ));
    }
}
