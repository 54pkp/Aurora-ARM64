//! Pick a native presentation path once, before starting the compositor.
//! Never change another display session, global driver or desktop configuration.
use super::{Result, Settings};
use std::{ffi::OsStr, fs, io, os::unix::fs::PermissionsExt, path::Path};

fn only_panel(drm: &Path) -> io::Result<bool> {
    let mut found = false;
    for entry in fs::read_dir(drm)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().unwrap_or_default();
        if !name.starts_with("card") || !name.contains('-') {
            continue;
        }
        let path = entry.path();
        let state = fs::read_to_string(path.join("status"))?;
        if name == "card1-DSI-1" {
            found = state.trim() == "connected"
                && fs::read_to_string(path.join("modes"))?
                    .lines()
                    .any(|v| v.trim() == "1080x1920");
        } else if !name.contains("-Writeback-") && state.trim() != "disconnected" {
            // Do not guess the topology if an external output is ambiguous.
            return Ok(false);
        }
    }
    Ok(found)
}

fn supported(board: &Path, drm: &Path, package: &Path) -> io::Result<bool> {
    let compatible = fs::read(board.join("compatible"))?;
    if !compatible.split(|v| *v == 0).any(|v| v == b"ayn,odin3") || !only_panel(drm)? {
        return Ok(false);
    }
    let driver = fs::read_link(drm.join("card1/device/driver"))?;
    if driver.file_name() != Some(OsStr::new("msm_dpu")) {
        return Ok(false);
    }
    let lab = package.join("libexec/sway-rotation");
    let binary = fs::symlink_metadata(lab.join("sway"))?;
    let library = fs::symlink_metadata(lab.join("libwlroots-0.20.so"))?;
    Ok(binary.is_file() && binary.permissions().mode() & 0o111 != 0 && library.is_file() && library.len() > 0)
}

pub(super) fn select(request: Settings, package: &Path) -> Settings {
    select_if(request, || {
        supported(Path::new("/proc/device-tree"), Path::new("/sys/class/drm"), package).unwrap_or(false)
    })
}

fn select_if(mut request: Settings, eligible: impl FnOnce() -> bool) -> Settings {
    // An explicit renderer or lab flag keeps its original meaning.
    if !request.headless
        && !request.stock
        && request.lab.is_none()
        && !request.vulkan
        && request.transform == 90
        && request.hz == 120
        && eligible()
    {
        request.vulkan = true;
        request.lab = Some(true);
    }
    request
}

pub(super) fn report(args: &[impl AsRef<OsStr>]) -> Result<()> {
    let request = Settings::parse(args)?;
    let exe = std::env::current_exe()?;
    let selected = select(request, exe.parent().ok_or("missing package directory")?);
    println!(
        "{}",
        serde_json::json!({
            "scope":"plan",
            "renderer":if selected.vulkan {"vulkan"} else {"gles2"},
            "auto":selected!=request,
            "private":selected.lab.is_some(),
            "rotation_candidate":selected.lab==Some(true),
            "hz":selected.hz, "transform":selected.transform, "physical":null
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_implicit_rotation_in_other_modes_or_explicit_controls() {
        for args in [
            vec!["--virtual"],
            vec!["--drm", "--reverse"],
            vec!["--drm", "--stock"],
            vec!["--drm", "--60hz"],
            vec!["--drm", "--vulkan"],
            vec!["--drm", "--lab-off"],
            vec!["--drm", "--lab-on"],
            vec!["--drm", "--stock", "--vulkan"],
        ] {
            let s = Settings::parse(&args).unwrap();
            assert_eq!(select_if(s, || panic!("unneeded hardware read")), s);
        }
        let s = Settings::parse(&["--drm"]).unwrap();
        assert_eq!(select_if(s, || false), s);
        let picked = select_if(s, || true);
        assert_eq!(picked.lab, Some(true));
        assert!(picked.vulkan);
    }
    #[test]
    fn only_matching_odin_and_single_connected_msm_panel_qualify() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in [
            "card1/device",
            "card1-DSI-1",
            "card1-DP-1",
            "card1-Writeback-1",
            "libexec/sway-rotation",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let write = |name: &str, x: &str| fs::write(root.join(name), x.as_bytes()).unwrap();
        let check = || supported(root, root, root).unwrap_or(false);
        write("compatible", "ayn,odin3\0qcom,sm8750\0");
        write("card1-DSI-1/status", "connected\n");
        write("card1-DSI-1/modes", "1080x1920\n1080x1920\n");
        write("card1-Writeback-1/status", "unknown\n");
        write("card1-DP-1/status", "disconnected\n");
        symlink("/sys/bus/platform/drivers/msm_dpu", root.join("card1/device/driver")).unwrap();
        write("libexec/sway-rotation/sway", "fixture");
        fs::set_permissions(root.join("libexec/sway-rotation/sway"), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!check());
        write("libexec/sway-rotation/libwlroots-0.20.so", "fixture");
        assert!(check());
        for (path, value) in [
            ("card1-DP-1/status", "connected"),
            ("card1-DP-1/status", "unknown"),
            ("compatible", "ayn,odin30\0"),
            ("card1-DSI-1/status", "disconnected"),
            ("card1-DSI-1/modes", "1920x1080"),
        ] {
            let prev = fs::read(root.join(path)).unwrap();
            write(path, value);
            assert!(!check(), "{path}");
            fs::write(root.join(path), prev).unwrap();
        }
        assert!(check());
    }
}
