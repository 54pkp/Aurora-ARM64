//! Query a single bounded snapshot which the bundled Sway froze when the
//! Aurora menu was mapped. Never infer scanout from the renderer, GPU or FPS.
use super::ipc;
use serde::Deserialize;
use serde_json::Value;
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};

#[derive(Deserialize, Debug, PartialEq, Eq, Clone, Copy)]
struct Record {
    version: u8,
    frames: u8,
    hardware: u8,
    direct: u8,
    zero_copy: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    NoFrames,
    Virtual(u8),
    Incomplete,
    Output { frames: u8, confirmed: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputSummary {
    pub view: Option<View>,
    pub internal_active: bool,
    pub external_active: bool,
    pub virtual_active: bool,
    pub active_connector: Option<String>,
    pub refresh_mhz: Option<u32>,
    pub hdr: Option<bool>,
}

fn powered_output(data: &Value, virtual_output: bool) -> Option<&Value> {
    let name = if virtual_output { "HEADLESS-1" } else { "DSI-1" };
    // Check identity before filtering lifecycle flags. A stale duplicate
    // or an unknown power state cannot confirm either presentation path.
    let outputs = data.as_array()?;
    // A mixed virtual/physical topology is not isolated per-output proof.
    if outputs.iter().any(|o| o["active"] != false && o["power"] != false
        && o["name"].as_str().is_none_or(|n| virtual_name(n) != virtual_output)) {
        return None;
    }
    let mut matches = outputs.iter().filter(|x| x["name"] == name);
    let single = matches.next()?;
    if matches.next().is_some() || single["active"] != true || single["power"] != true {
        return None;
    }
    Some(single)
}

// Sway reports mode refresh in mHz. Neither logical dimensions nor the
// buffer transform identifies the mode, and this snapshot has no FPS clock.
fn panel_hz(data: &Value) -> Option<String> {
    let mode = powered_output(data, false)?.get("current_mode")?;
    let mhz = i32::try_from(mode.get("refresh")?.as_u64()?).ok()?;
    if mhz == 0 {
        return None;
    }
    let rate = format!("{}.{:03}", mhz / 1000, mhz % 1000);
    Some(format!("{} Hz", rate.trim_end_matches('0').trim_end_matches('.')))
}

fn parse(data: &Value, virtual_output: bool) -> Option<View> {
    let single = powered_output(data, virtual_output)?;
    let evidence = single.get("aurora_before_menu")?;
    let r: Record = serde_json::from_value(evidence.clone()).ok()?;
    if r.version != 1 || r.frames > 120 || r.direct > r.frames || r.hardware > r.frames || r.zero_copy > r.direct.min(r.hardware)
    {
        return None;
    }
    // A tagged Xwayland report must satisfy the strict join; do not fall
    // back to the legacy counters if that independent proof is absent or bad.
    if let Some(per_frame) = evidence.get("xwayland_per_frame") {
        if virtual_output {
            return None;
        }
        let confirmed = r.hardware == r.frames
            && r.direct == r.frames
            && r.zero_copy == r.frames
            && mode_refresh_mhz(single).is_some_and(|mhz| {
                super::ab_report::xwayland_report_frames(&per_frame.to_string(), mhz)
                    == Some(u64::from(r.frames))
            });
        return Some(if confirmed {
            View::Output { frames: r.frames, confirmed: r.frames }
        } else {
            View::Incomplete
        });
    }
    Some(if virtual_output {
        if r.hardware > 0 || r.direct > 0 || r.zero_copy > 0 {
            return None;
        }
        View::Virtual(r.frames)
    } else if r.frames == 0 {
        View::NoFrames
    } else if r.hardware != r.frames || r.direct != 0 || r.zero_copy != 0 {
        // These are marginal totals, not a frame-by-frame attribution. Do not
        // let an aggregate-only 120/120 light up the UI as hardware-direct.
        View::Incomplete
    } else {
        View::Output { frames: r.frames, confirmed: 0 }
    })
}

fn virtual_name(name: &str) -> bool {
    ["HEADLESS-", "WL-", "X11-", "VIRTUAL-"].iter().any(|prefix| name.starts_with(*prefix))
}

fn sane_output_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn mode_refresh_mhz(output: &Value) -> Option<u32> {
    let raw = output.get("current_mode")?.get("refresh")?.as_u64()?;
    let mhz = i32::try_from(raw).ok()?;
    (mhz > 0).then_some(mhz as u32)
}

/// Only public compositor mode metadata, not the logical rect, a game buffer,
/// a saved preference, or evidence that a frame was presented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CurrentOutputMode {
    pub(crate) connector: String,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
    pub(crate) refresh_mhz: u32,
}

pub(super) fn current_mode_fields(output: &Value) -> Option<(u32, u32, Option<u32>)> {
    let mode = output.get("current_mode")?;
    let dimension = |k: &str| u32::try_from(mode.get(k)?.as_u64()?).ok().filter(|n| (1..=16384).contains(n));
    Some((dimension("width")?, dimension("height")?, mode_refresh_mhz(output)))
}

fn current_output_mode(data: &Value) -> Option<CurrentOutputMode> {
    let outputs = data.as_array()?;
    let mut active = outputs.iter().filter(|o| o["active"] != false);
    let selected = active.next()?;
    if active.next().is_some() || selected["active"] != true || selected["power"] != true {
        return None;
    }
    let name = selected["name"].as_str().filter(|name| sane_output_name(name))?;
    if !["DSI-", "eDP-", "DP-", "HDMI-", "DVI-", "VGA-"].iter().any(|p| name.starts_with(p))
        || outputs.iter().filter(|o| o["name"].as_str() == Some(name)).count() != 1
    { return None; }
    let (width_px, height_px, refresh_mhz) = current_mode_fields(selected)?;
    Some(CurrentOutputMode { connector: name.to_owned(), width_px, height_px, refresh_mhz: refresh_mhz? })
}

/// Displayed physical axis order for the Properties resolution readout only.
/// Keep CurrentOutputMode in native KMS order for every other consumer.
fn property_display_size(data: &Value) -> Option<(u32, u32)> {
    let raw = current_output_mode(data)?;
    // current_output_mode already verifies a single, unique powered physical
    // connector with valid native dimensions and refresh; read its transform
    // from the same GET_OUTPUTS reply, never the scaled logical rect.
    let selected = data.as_array()?.iter()
        .find(|output| output["name"].as_str() == Some(raw.connector.as_str()))?;
    match selected.get("transform")?.as_str()? {
        "normal" | "180" | "flipped" | "flipped-180" => Some((raw.width_px, raw.height_px)),
        "90" | "270" | "flipped-90" | "flipped-270" => Some((raw.height_px, raw.width_px)),
        _ => None,
    }
}

fn parse_summary(data: &Value, virtual_output: bool) -> Option<OutputSummary> {
    let outputs = data.as_array()?;
    let view = parse(data, virtual_output);
    let mut internal: Option<&Value> = None;
    let mut external: Option<&Value> = None;
    let mut virtual_out: Option<&Value> = None;
    for output in outputs {
        if output["active"] != true || output["power"] != true {
            continue;
        }
        let Some(name) = output.get("name").and_then(Value::as_str).filter(|n| sane_output_name(n)) else {
            continue;
        };
        if virtual_name(name) != virtual_output { continue; }
        if virtual_name(name) {
            virtual_out.get_or_insert(output);
        } else if name.starts_with("DSI-") || name.starts_with("eDP-") {
            internal.get_or_insert(output);
        } else if name.starts_with("DP-")
            || name.starts_with("HDMI-")
            || name.starts_with("DVI-")
            || name.starts_with("VGA-")
        {
            external.get_or_insert(output);
        }
    }
    let primary = if virtual_output { virtual_out } else { internal.or(external) };
    if view.is_none() && primary.is_none() {
        return None;
    }
    Some(OutputSummary {
        view,
        internal_active: internal.is_some(),
        external_active: external.is_some(),
        virtual_active: virtual_out.is_some(),
        active_connector: primary.and_then(|o| o.get("name")?.as_str()).map(str::to_owned),
        refresh_mhz: primary.and_then(mode_refresh_mhz),
        hdr: primary.and_then(|o| o.get("hdr")?.as_bool()),
    })
}

// Sway clears its rolling physical history on unmap/destroy and exposes a
// frozen sample only once the NEXT menu maps. Never poll, force a repaint,
// or treat a Wayland barrier or an empty frame history as scanout evidence.
pub(crate) struct DrawerCloseWindow {
    started: std::time::Instant,
    watchdog: super::scanout_guard::ScanoutWatchdog,
    token: std::sync::Arc<()>,
    sample_due: bool,
}

#[derive(Default)]
struct CloseEpoch {
    latest: Option<std::sync::Arc<()>>,
    window: Option<DrawerCloseWindow>,
}

impl CloseEpoch {
    fn begin(&mut self, token: &std::sync::Arc<()>) {
        self.latest = Some(token.clone());
        self.window = None;
    }

    fn current(&self, token: &std::sync::Arc<()>) -> bool {
        self.latest.as_ref().is_some_and(|v| std::sync::Arc::ptr_eq(v, token))
    }

    fn release(&mut self, window: DrawerCloseWindow) {
        if self.current(&window.token) { self.window = Some(window); }
    }

    fn take_due(&mut self) -> Option<DrawerCloseWindow> {
        if self.window.as_ref().is_some_and(|w| w.sample_due) { self.window.take() } else { None }
    }
}

static CLOSED_DRAWER: std::sync::Mutex<CloseEpoch> =
    std::sync::Mutex::new(CloseEpoch { latest: None, window: None });

impl DrawerCloseWindow {
    fn new() -> Self {
        let mut watchdog = super::scanout_guard::ScanoutWatchdog::default();
        watchdog.begin_overlay_drawer_close(0);
        Self { started: std::time::Instant::now(), watchdog, token: std::sync::Arc::new(()), sample_due: false }
    }

    pub(crate) fn begin() -> Self {
        let window = Self::new();
        CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).begin(&window.token);
        tracing::debug!("Odin drawer close: unmapping, scanout unconfirmed");
        window
    }

    pub(crate) fn released(self) {
        tracing::debug!(release_ms = self.started.elapsed().as_millis() as u64,
            "Odin drawer close: destroy acknowledged, awaiting a physical window");
        CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).release(self);
    }
}

pub(crate) fn next_menu_frame() {
    if let Some(w) = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).window.as_mut() {
        w.sample_due = true;
    }
}

// Aggregate eligibility alone cannot establish stable return to a game.
// Use the existing three-way join of wp_presentation, KMS vblanks and observed
// FB changes on the same DSI primary. Never stitch a later live snapshot to it.
fn verified_close_times(data: &Value) -> Option<Vec<u64>> {
    let out = powered_output(data, false)?;
    let evidence = out.get("aurora_before_menu")?;
    let raw = evidence.get("xwayland_per_frame")?;
    let Some(View::Output { frames, confirmed }) = parse(data, false) else { return None };
    if !(3..=120).contains(&frames) || frames != confirmed { return None; }
    let rows = raw.get("feedback")?.as_array()?;
    if rows.len() != usize::from(frames) { return None; }
    rows.iter().map(|f| f.get("present_ns")?.as_u64()).collect()
}

pub(crate) fn schedule_close_sample(rt: &tokio::runtime::Runtime) {
    let Some(mut window) = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).take_due() else { return };
    let Some(request) = Request::detect(false) else { return };
    rt.spawn(async move {
        use crate::bigpicture::system::SystemStatus;
        let sample = request.outputs().await.and_then(|outputs| verified_close_times(&outputs));
        let stats = sample.as_deref().and_then(SystemStatus::joined_interval_stats);
        let frames = sample.as_ref().and_then(|s| u8::try_from(s.len()).ok());
        let (cpu_pct, gpu_pct) = SystemStatus::cached_host_load();
        let state = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner());
        if !state.current(&window.token) { return; }
        let confirmed = stats.is_some() && frames.is_some_and(|n| window.watchdog.confirm_drawer_window(n, n));
        // Host load is contextual and is never evidence of direct presentation.
        tracing::info!(?frames, confirmed, intervals_ms = ?stats, ?cpu_pct, ?gpu_pct,
            since_close_ms = window.started.elapsed().as_millis() as u64,
            "Odin drawer close: frozen physical presentation window");
    });
}

pub(crate) struct Request {
    socket: PathBuf,
    pid: i32,
    demo: bool,
}

impl Request {
    pub(crate) fn detect(demo: bool) -> Option<Self> {
        let marked = |k| env::var(k).as_deref() == Ok("1");
        if !marked("AURORA_ODIN_SESSION") {
            return None;
        }
        if demo {
            if !marked("AURORA_BEFORE_MENU_FIXTURE")
                || !marked("AURORA_ISOLATED_PROBE")
                || !marked("AURORA_WAYLAND_PROBE")
                || !marked("AURORA_MENU_PROBE")
                || env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/tmp/run")
                || Path::new("/dev/input").exists()
                || Path::new("/dev/dri/card1").exists()
            {
                return None;
            }
        } else if super::drm_probe::virtual_session() {
            return None;
        }
        let runtime = env::var_os("XDG_RUNTIME_DIR")?;
        let socket = PathBuf::from(env::var_os("SWAYSOCK")?);
        let pid = env::var("AURORA_SWAY_PID").ok()?.parse::<i32>().ok()?;
        if !socket.is_absolute() || socket.parent() != Some(Path::new(&runtime)) || pid <= 1 {
            return None;
        }
        Some(Self { socket, pid, demo })
    }
    pub(crate) async fn read_summary(self) -> Option<OutputSummary> {
        parse_summary(&self.outputs().await?, self.demo)
    }

    /// Read-only. Available without a recording grant; never returns scene or
    /// account identity. Ambiguous topology, fixture and missing mode yield None.
    pub(crate) async fn read_current_mode(self) -> Option<CurrentOutputMode> {
        current_output_mode(&self.verified_mode_outputs().await?)
    }

    /// Properties can describe the orientation of the active physical display,
    /// not the game's render buffer or an applied resolution override.
    pub(crate) async fn read_property_display_size(self) -> Option<(u32, u32)> {
        property_display_size(&self.verified_mode_outputs().await?)
    }

    async fn verified_mode_outputs(&self) -> Option<Value> {
        if self.demo { return None; }
        let peer = super::recording_scope::ManagedPeer::current()?;
        let outputs = self.outputs().await?;
        if super::recording_scope::ManagedPeer::current().as_ref() != Some(&peer) {
            return None;
        }
        Some(outputs)
    }

    pub(crate) async fn read_panel_hz(self) -> Option<String> {
        if self.demo {
            return None;
        }
        panel_hz(&self.outputs().await?)
    }

    async fn outputs(&self) -> Option<Value> {
        timeout(Duration::from_millis(400), async {
            let mut socket = UnixStream::connect(&self.socket).await.ok()?;
            let peer = socket.peer_cred().ok()?;
            // SAFETY: geteuid has no preconditions.
            if peer.pid() != Some(self.pid) || peer.uid() != unsafe { libc::geteuid() } {
                return None;
            }
            ipc::outputs(&mut socket).await.ok()
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn w13_current_mode_uses_only_one_powered_physical_connector_and_current_mode() {
        let p = json!({"name":"DSI-1","active":true,"power":true,
            "rect":{"width":1280,"height":720},"modes":[{"width":3840,"height":2160,"refresh":120000}],
            "current_mode":{"width":1080,"height":1920,"refresh":59940}});
        assert_eq!(current_output_mode(&json!([p.clone()])), Some(CurrentOutputMode {
            connector:"DSI-1".into(), width_px:1080, height_px:1920, refresh_mhz:59940,
        }));
        let mut bad = p.clone();
        bad["name"] = json!("HEADLESS-1");
        assert!(current_output_mode(&json!([bad])).is_none());
        let mut stale = p.clone();
        stale["active"] = json!(false);
        assert!(current_output_mode(&json!([p.clone(),stale])).is_none());
        assert!(current_output_mode(&json!([p.clone(),{"name":"DP-1","power":true}])).is_none());
        for key in ["width", "height", "refresh"] {
            let mut invalid = p.clone();
            invalid["current_mode"][key] = json!(0);
            assert!(current_output_mode(&json!([invalid])).is_none());
        }
    }

    #[test]
    fn property_display_size_obeys_transform_without_changing_native_mode() {
        let mut p = json!({"name":"DSI-1","active":true,"power":true,
            "rect":{"width":960,"height":540}, "scale":2.0,
            "current_mode":{"width":1080,"height":1920,"refresh":59940}});
        for (transform, expected) in [
            ("normal", (1080, 1920)), ("180", (1080, 1920)),
            ("flipped", (1080, 1920)), ("flipped-180", (1080, 1920)),
            ("90", (1920, 1080)), ("270", (1920, 1080)),
            ("flipped-90", (1920, 1080)), ("flipped-270", (1920, 1080)),
        ] {
            p["transform"] = json!(transform);
            let reply = json!([p.clone()]);
            assert_eq!(property_display_size(&reply), Some(expected), "{transform}");
            assert_eq!(current_mode_fields(&p), Some((1080, 1920, Some(59940))));
            assert_eq!(current_output_mode(&reply), Some(CurrentOutputMode {
                connector:"DSI-1".into(), width_px:1080, height_px:1920, refresh_mhz:59940,
            }));
        }
        for unknown in [Value::Null, json!(""), json!("45"), json!(90), json!("Normal")] {
            p["transform"] = unknown;
            assert!(property_display_size(&json!([p.clone()])).is_none());
            assert!(current_output_mode(&json!([p.clone()])).is_some());
        }
        p.as_object_mut().unwrap().remove("transform");
        assert!(property_display_size(&json!([p.clone()])).is_none());
        p["transform"] = json!("90");
        assert!(property_display_size(&json!([])).is_none());
        assert!(property_display_size(&json!([p.clone(), {"name":"DP-1","active":true,"power":true}])).is_none());
        let mut duplicate = p.clone();
        duplicate["active"] = json!(false);
        assert!(property_display_size(&json!([p.clone(),duplicate])).is_none());
        let mut virtual_out = p.clone();
        virtual_out["name"] = json!("HEADLESS-1");
        assert!(property_display_size(&json!([virtual_out])).is_none());
        let mut unpowered = p.clone();
        unpowered["power"] = json!(false);
        assert!(property_display_size(&json!([unpowered])).is_none());
        let mut invalid = p.clone();
        invalid["current_mode"]["refresh"] = json!(0);
        assert!(property_display_size(&json!([invalid])).is_none());
    }

    #[test]
    fn panel_mode_uses_only_powered_dsi_current_refresh() {
        let mut p = json!({"name":"DSI-1","active":true,"power":true,
            "modes":[{"refresh":120000}],"current_mode":{"refresh":59940}});
        let other = json!({"name":"DP-1","active":true,"power":true,"current_mode":{"refresh":144000}});
        assert_eq!(panel_hz(&json!([other, p])).as_deref(), Some("59.94 Hz"));
        assert_eq!(panel_hz(&json!([other])), None);
        assert_eq!(panel_hz(&json!([p, p])), None);
        for (rate, label) in [(120000, "120 Hz"), (119881, "119.881 Hz"), (60001, "60.001 Hz")] {
            p["current_mode"]["refresh"] = json!(rate);
            assert_eq!(panel_hz(&json!([p])).as_deref(), Some(label));
        }
        for invalid in [json!(0), json!(-1), json!(2147483648_u64), json!("60000"), json!(true), json!(null)] {
            p["current_mode"]["refresh"] = invalid;
            assert_eq!(panel_hz(&json!([p])), None);
        }
        assert!(p.as_object_mut().unwrap().remove("current_mode").is_some());
        assert_eq!(panel_hz(&json!([p])), None);
    }

    #[test]
    fn w33_virtual_or_unknown_output_cannot_certify_physical_presentation() {
        let panel = json!({"name":"DSI-1","active":true,"power":true});
        let uncertain = json!({"name":"HEADLESS-1","power":true});
        assert!(parse(&json!([panel.clone()]), false).is_none());
        assert!(powered_output(&json!([panel, uncertain]), false).is_none());
    }

    #[test]
    fn require_one_explicitly_powered_output() {
        let panel = json!({"name":"DSI-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":6,"hardware":6,"direct":6,"zero_copy":6
        }});
        let other = json!({"name":"DP-1","active":true,"power":true});
        assert_eq!(
            parse(&json!([other, panel]), false),
            Some(View::Incomplete)
        );
        let stale = json!({"name":"DSI-1","active":false,"power":false});
        assert_eq!(parse(&json!([panel, stale]), false), None);
        assert_eq!(parse(&json!([stale, panel]), false), None);
        for key in ["active", "power"] {
            let mut bad = panel.clone();
            assert!(bad.as_object_mut().unwrap().remove(key).is_some());
            assert_eq!(parse(&json!([bad]), false), None);
            for value in [json!(null), json!(false), json!(0), json!("true")] {
                bad[key] = value;
                assert_eq!(parse(&json!([bad]), false), None);
            }
        }
    }

    #[test]
    fn require_direct_scene_and_presentation_for_the_same_output() {
        let mut d = json!([{"name":"DSI-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":120,"hardware":120,"direct":110,"zero_copy":110
        }}]);
        assert_eq!(
            parse(&d, false),
            Some(View::Incomplete)
        );
        assert_eq!(parse(&d, true), None);
        let both = json!([d[0], d[0]]);
        assert_eq!(parse(&both, false), None);
        for (k, v) in [
            ("version", 2),
            ("frames", 121),
            ("hardware", -1),
            ("direct", 121),
            ("zero_copy", 111),
        ] {
            let mut bad = d.clone();
            bad[0]["aurora_before_menu"][k] = json!(v);
            assert_eq!(parse(&bad, false), None);
        }
        d[0]["aurora_before_menu"]["zero_copy"] = json!(0);
        assert_eq!(parse(&d, false), Some(View::Incomplete));
        d[0]["aurora_before_menu"]["direct"] = json!(0);
        assert_eq!(
            parse(&d, false),
            Some(View::Output {
                frames: 120,
                confirmed: 0
            })
        );
        d[0]["aurora_before_menu"]["hardware"] = json!(0);
        assert_eq!(parse(&d, false), Some(View::Incomplete));
        d[0]["name"] = json!("HEADLESS-1");
        assert_eq!(parse(&d, true), Some(View::Virtual(120)));
        assert_eq!(parse(&d, false), None);
        d[0]["aurora_before_menu"]["hardware"] = json!(1);
        assert_eq!(parse(&d, true), None);
    }

    #[test]
    fn late_releases_and_duplicate_menu_frames_do_not_reuse_a_close_epoch() {
        let mut state = CloseEpoch::default();
        let a = DrawerCloseWindow::new();
        let old_token = a.token.clone();
        state.begin(&a.token);
        let b = DrawerCloseWindow::new();
        state.begin(&b.token);
        state.release(a);
        assert!(state.window.is_none());
        assert!(!state.current(&old_token));
        state.release(b);
        assert!(state.take_due().is_none());
        state.window.as_mut().unwrap().sample_due = true;
        let sampling = state.take_due().unwrap();
        assert!(state.take_due().is_none());
        assert!(state.current(&sampling.token));
        state.begin(&DrawerCloseWindow::new().token);
        assert!(!state.current(&sampling.token));
    }

    #[test]
    fn only_contiguous_game_presentations_on_one_panel_plane_can_settle_return() {
        let target = json!({"xid":42,"pid":730,"container":98,"output":"DSI-1","refresh_mhz":120000});
        let times = [105_000_000u64, 113_333_000, 121_666_000];
        let snaps: Vec<_> = (0..=9).map(|i| {
            let start = 100_000_000 + i * 4_000_000;
            let fb = [40,40,41,41,42,42,43,43,43,43][i as usize];
            json!({"begin_ns":start,"end_ns":start+200_000,"crtc":118,"plane_count":1,
                "primary_plane_id":47,"primary_fb_id":fb})
        }).collect();
        let frames: Vec<_> = times.iter().enumerate().map(|(i, at)| json!({
            "xid":42,"output":"DSI-1","clock":"CLOCK_MONOTONIC","seq":10+i,"present_ns":at,"flags":15})).collect();
        let vblanks: Vec<_> = times.iter().enumerate().map(|(i, at)| json!({
            "seq":10+i,"vblank_ns":at,"crtc":118,"plane_id":47,"fb_id":41+i})).collect();
        let data = json!([{"name":"DSI-1","active":true,"power":true,"current_mode":{"refresh":120000},
            "aurora_before_menu":{"version":1,"frames":3,"direct":3,"hardware":3,"zero_copy":3,
                "xwayland_per_frame":{"schema":1,"capture_error":null,"discarded":0,"target_before":target,
                    "target_after":target,"feedback":frames,"vblanks":vblanks,"snapshots":snaps}}}]);
        assert_eq!(verified_close_times(&data), Some(times.to_vec()));
        for (row, key, value) in [("feedback", "xid", 99), ("feedback", "flags", 7),
            ("vblanks", "seq", 123), ("snapshots", "plane_count", 2),
            ("snapshots", "primary_plane_id", 90)] {
            let mut wrong = data.clone();
            wrong[0]["aurora_before_menu"]["xwayland_per_frame"][row][1][key] = json!(value);
            assert_eq!(verified_close_times(&wrong), None);
        }
    }

    #[test]
    fn aggregates_or_mixed_outputs_cannot_confirm_a_physical_close() {
        let panel = json!({"name":"DSI-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":120,"hardware":120,"direct":120,"zero_copy":120}});
        let mut fake = json!({"name":"HEADLESS-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":120,"hardware":0,"direct":0,"zero_copy":0}});
        assert!(verified_close_times(&json!([panel])).is_none());
        for demo in [true, false] { assert_eq!(parse(&json!([panel, fake]), demo), None); }
        fake["aurora_before_menu"]["direct"] = json!(120);
        assert_eq!(parse(&json!([fake]), true), None);
        assert!(parse_summary(&json!([panel]), true).is_none());
        assert!(parse_summary(&json!([fake]), false).is_none());
    }

    #[test]
    fn tagged_xwayland_refuses_to_fall_back_to_zero_copy_counters() {
        let mut data = json!([{"name":"DSI-1","active":true,"power":true,
            "current_mode":{"refresh":120000},"aurora_before_menu":{
            "version":1,"frames":6,"hardware":6,"direct":6,"zero_copy":6,
            "xwayland_per_frame":{"schema":1,"alignment":{"state":"aligned","matched":6}}
        }}]);
        assert_eq!(parse(&data, false), Some(View::Incomplete));
        data[0]["aurora_before_menu"]["xwayland_per_frame"] = Value::Null;
        assert_eq!(parse(&data, false), Some(View::Incomplete));
        data[0]["aurora_before_menu"].as_object_mut().unwrap().remove("xwayland_per_frame");
        assert_eq!(parse(&data, false), Some(View::Incomplete));
    }

    #[test]
    fn output_summary_distinguishes_internal_docked_and_hdr_state() {
        let internal = json!([{
            "name": "DSI-1",
            "active": true,
            "power": true,
            "hdr": false,
            "current_mode": {"width": 1080, "height": 1920, "refresh": 120000},
            "aurora_before_menu": {"version": 1, "frames": 60, "hardware": 60, "direct": 60, "zero_copy": 60}
        }]);
        let summary = parse_summary(&internal, false).unwrap();
        assert!(summary.internal_active && !summary.external_active && !summary.virtual_active);
        assert_eq!(summary.active_connector.as_deref(), Some("DSI-1"));
        assert_eq!(summary.refresh_mhz, Some(120000));
        assert_eq!(summary.hdr, Some(false));
        assert_eq!(summary.view, Some(View::Incomplete));

        let docked = json!([
            {"name": "DSI-1", "active": false, "power": false, "current_mode": {"refresh": 120000}},
            {"name": "DP-1", "active": true, "power": true, "hdr": true, "current_mode": {"refresh": 60000}}
        ]);
        let summary = parse_summary(&docked, false).unwrap();
        assert!(!summary.internal_active && summary.external_active);
        assert_eq!(summary.active_connector.as_deref(), Some("DP-1"));
        assert_eq!(summary.refresh_mhz, Some(60000));
        assert_eq!(summary.hdr, Some(true));
        assert_eq!(summary.view, None);
    }
}
