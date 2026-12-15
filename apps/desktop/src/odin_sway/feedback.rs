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
    let r: Record = serde_json::from_value(single.get("aurora_before_menu")?.clone()).ok()?;
    if r.version != 1 || r.frames > 120 || r.direct > r.frames || r.hardware > r.frames || r.zero_copy > r.direct.min(r.hardware)
    {
        return None;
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
    pub(crate) async fn read(self) -> Option<View> {
        parse(&self.outputs().await?, self.demo)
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
}
