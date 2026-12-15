//! Standalone test binary for odin3-compat-test.py, never linked into the
//! launcher. The namespace has no user manager, hence no real game scopes.
//! Use only our synthetic application and console in this private cgroup.
#![cfg(all(test, target_os = "linux"))]
#![allow(dead_code)]
use std::{env, fs, path::Path, time::Duration};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[path = "../apps/desktop/src/odin_sway/focus.rs"]
mod focus;
#[path = "../apps/desktop/src/odin_sway/ipc.rs"]
mod ipc;

fn expected_peer(key: &str, path: &str) -> Result<u32> {
    let pid = env::var(key)?.parse::<u32>()?;
    if pid <= 1 || fs::read_link(format!("/proc/{pid}/exe"))? != Path::new(path) {
        return Err("unexpected test peer".into());
    }
    Ok(pid)
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "run with odin3-compat-test.py --focus-probe in the dedicated bubblewrap namespace"]
async fn private_focus() -> Result<()> {
    // SAFETY: geteuid takes no pointers.
    assert_ne!(unsafe { libc::geteuid() }, 0);
    assert_eq!(env::var("AURORA_ISOLATED_PROBE")?, "1");
    assert_eq!(env::var("XDG_RUNTIME_DIR")?, "/tmp/run");
    assert_eq!(env::var("HOME")?, "/tmp/home");
    assert_eq!(env::current_exe()?, Path::new("/app/odin3-focus-probe"));
    assert!(!Path::new("/dev/input").exists() && !Path::new("/run/dbus/system_bus_socket").exists());
    assert!(!fs::read_dir("/dev/dri")?.any(|e| e.unwrap().file_name().as_encoded_bytes().starts_with(b"card")));
    let wm = expected_peer("TEST_SWAY_PID", "/app/sway/sway")?;
    let launcher = expected_peer("TEST_LAUNCHER_PID", "/app/odin3-present")?;
    let sock = env::var("SWAYSOCK")?;
    assert_eq!(Path::new(&sock).parent(), Some(Path::new("/tmp/run")));
    let mut events = ipc::Events::connect(&sock, wm).await?;
    let mut output_channel = tokio::net::UnixStream::connect(&sock).await?;
    assert_eq!(output_channel.peer_cred()?.pid(), Some(wm as i32));
    let outputs = ipc::outputs(&mut output_channel).await?;
    let [screen] = outputs.as_array().unwrap().as_slice() else {
        panic!("expected one virtual output")
    };
    assert_eq!(screen["name"], "HEADLESS-1");
    assert_eq!(screen["active"], true);
    let group = fs::read_to_string("/proc/self/cgroup")?;
    let control = env::var("TEST_CONTROL")? == "1";
    let mut watch = focus::Watch::new(launcher, |pid| {
        if control {
            return None;
        }
        focus::identify(pid, launcher, |actual, comm| {
            let known = matches!(
                comm.trim(),
                "conhost.exe" | "wineconsole.exe" | "odin3-sample.ex" | "odin3-sample"
            );
            (known && actual == group).then(|| "synthetic".to_string())
        })
    });
    watch.fixture_launcher = true;
    fs::write("/tmp/run/focus-listening", b"")?;
    tokio::time::timeout(Duration::from_secs(38), events.run(launcher, watch)).await?
}
