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
    let mut matches = data.as_array()?.iter().filter(|x| x["name"] == name);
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
        if r.hardware > 0 || r.zero_copy > 0 {
            return None;
        }
        View::Virtual(r.frames)
    } else if r.frames == 0 {
        View::NoFrames
    } else if r.hardware != r.frames || r.zero_copy != r.direct {
        // Direct eligibility alone cannot establish a successful scanout.
        View::Incomplete
    } else {
        View::Output {
            frames: r.frames,
            confirmed: r.zero_copy,
        }
    })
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
        if name.starts_with("HEADLESS-") {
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
    let primary = if external.is_some() && internal.is_none() {
        external
    } else {
        internal.or(external).or(virtual_out)
    };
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
    sample_due: bool,
}
static CLOSED_DRAWER: std::sync::Mutex<Option<DrawerCloseWindow>> = std::sync::Mutex::new(None);

impl DrawerCloseWindow {
    pub(crate) fn begin() -> Self {
        let mut watchdog = super::scanout_guard::ScanoutWatchdog::default();
        watchdog.begin_overlay_drawer_close(0);
        *CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()) = None;
        tracing::debug!("Odin drawer close: unmapping, scanout unconfirmed");
        Self { started: std::time::Instant::now(), watchdog, sample_due: false }
    }

    pub(crate) fn released(self) {
        tracing::debug!(release_ms = self.started.elapsed().as_millis() as u64,
            "Odin drawer close: destroy acknowledged, awaiting a physical window");
        *CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(self);
    }
}

pub(crate) fn next_menu_frame() {
    if let Some(window) = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        window.sample_due = true;
    }
}

pub(crate) fn schedule_close_sample(rt: &tokio::runtime::Runtime) {
    let started = {
        let mut guard = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner());
        let Some(window) = guard.as_mut() else { return };
        if !std::mem::take(&mut window.sample_due) { return; }
        window.started
    };
    let Some(request) = Request::detect(false) else { return };
    rt.spawn(async move {
        let sample = request.read().await;
        let mut guard = CLOSED_DRAWER.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_none_or(|w| w.started != started) { return; }
        let mut window = guard.take().unwrap();
        let confirmed = match sample {
            Some(View::Output { frames, confirmed }) => window.watchdog.confirm_drawer_window(frames, confirmed),
            _ => false,
        };
        tracing::info!(?sample, confirmed, since_close_ms = started.elapsed().as_millis() as u64,
            "Odin drawer close: next mapped menu's physical presentation window");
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
        } else if env::var_os("AURORA_ISOLATED_PROBE").is_some() || env::var_os("AURORA_WAYLAND_PROBE").is_some() {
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
    #[allow(dead_code)]
    pub(crate) async fn read(self) -> Option<View> {
        parse(&self.outputs().await?, self.demo)
    }

    pub(crate) async fn read_summary(self) -> Option<OutputSummary> {
        parse_summary(&self.outputs().await?, self.demo)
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
    fn require_one_explicitly_powered_output() {
        let panel = json!({"name":"DSI-1","active":true,"power":true,"aurora_before_menu":{
            "version":1,"frames":6,"hardware":6,"direct":6,"zero_copy":6
        }});
        let other = json!({"name":"DP-1","active":true,"power":true});
        assert_eq!(
            parse(&json!([other, panel]), false),
            Some(View::Output { frames: 6, confirmed: 6 })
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
            Some(View::Output {
                frames: 120,
                confirmed: 110
            })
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
        assert_eq!(parse(&data, false), Some(View::Output { frames: 6, confirmed: 6 }));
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
        assert_eq!(summary.view, Some(View::Output { frames: 60, confirmed: 60 }));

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
