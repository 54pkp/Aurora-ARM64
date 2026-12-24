use aurora_steam_ui_headless::{CaptureViewport, FixtureSet, FixtureTexture, RenderOnly, Scene};
use std::{
    env,
    error::Error,
    ffi::OsString,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

const USAGE: &str = "\
usage: aurora-steam-ui-headless OUTPUT.png
       aurora-steam-ui-headless SCENE OUTPUT.png [--fixture-dir DIR | --texture PNG_OR_JPEG]
       aurora-steam-ui-headless --all NEW_DIRECTORY [--fixture-dir DIR | --texture PNG_OR_JPEG]
       aurora-steam-ui-headless --list-scenes
       aurora-steam-ui-headless --tb15-library-batch NEW_DIRECTORY --fixture-dir DIR --evidence JSON
All outputs must be fresh. --texture overrides only home-recents-textured.\nOptional --detail-footer-probe (last argument): measured TUNIC detail-chrome with --fixture-dir only; diagnostic, not parity.
Fixture settings-chrome and --all require AURORA_HEADLESS_CAPTURE_LAYOUT_DIR.
Optional recorded state: AURORA_HEADLESS_SETTINGS_STATE_FILE (anonymous .settings-state.json).
Opt-in settings-display-color-entry (narrow parent ROI, not --all): AURORA_HEADLESS_DISPLAY_COLOR_STATE_FILE.\nOpt-in settings-internet-peer (anonymous scrolled rows, not --all): AURORA_HEADLESS_INTERNET_PEER_STATE_FILE.";

enum Assets {
    Synthetic,
    Texture(FixtureTexture),
    Directory(FixtureSet),
}

fn write_frame(
    gate: &RenderOnly,
    scene: Scene,
    output: &Path,
    assets: &Assets,
    viewport: Option<&CaptureViewport>,
) -> Result<(), Box<dyn Error>> {
    let frame = match assets {
        Assets::Directory(fixtures) => match viewport {
            Some(measured) => {
                gate.capture_with_measured_fixture(scene, fixtures, measured.clone())?
            }
            None => gate.capture_with_fixture(scene, fixtures)?,
        },
        Assets::Texture(texture) if scene == Scene::HomeRecentsTextured => {
            gate.capture_with_texture(scene, texture)?
        }
        _ => gate.capture(scene)?,
    };
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    frame.write_png(file)?;
    println!("{}: 1920x1080 => {}", scene.name(), output.display());
    Ok(())
}

fn parse_assets(args: &[OsString], scene: Option<Scene>) -> Result<Assets, Box<dyn Error>> {
    match args {
        [] => Ok(Assets::Synthetic),
        [flag, path] if flag == "--fixture-dir" => {
            let fixture = FixtureSet::read(Path::new(path))?;
            for source in fixture.missing_sources() {
                eprintln!("fixture source missing (not a parity pass): {source}");
            }
            Ok(Assets::Directory(fixture))
        }
        [flag, path]
            if flag == "--texture" && scene.is_none_or(|s| s == Scene::HomeRecentsTextured) =>
        {
            Ok(Assets::Texture(FixtureTexture::read_image(Path::new(path))?))
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut gate = RenderOnly::from_flag(env::var_os("AURORA_HEADLESS_RENDER_ONLY").as_deref())?;
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    if let [cmd, out, fixture, root, evidence, index] = args.as_slice() {
        if cmd == "--tb15-library-batch" && fixture == "--fixture-dir" && evidence == "--evidence" {
            return gate.write_tb15_batch(Path::new(out), Path::new(root), Path::new(index));
        }
    }
    let detail_probe = args.last().is_some_and(|a| a == "--detail-footer-probe");
    if detail_probe {
        args.pop();
    }
    if args.len() == 1 && args[0] == "--list-scenes" {
        println!("{}", Scene::GameMenuRowDiagnostic.name());
        for scene in Scene::ALL {
            println!("{}", scene.name());
        }
        println!("{}", Scene::SettingsDisplayColorEntry.name());
        println!("{}", Scene::SettingsInternetPeer.name());
        println!("{}", Scene::PowerBackdropDiagnostic.name());
        println!("{}", Scene::ControllerLayoutShellDiagnostic.name());
        return Ok(());
    }
    let (scene, output, assets) = match args.as_slice() {
        [output] if !output.to_string_lossy().starts_with("--") => (
            Some(Scene::HomeFooterWash),
            PathBuf::from(output),
            Assets::Synthetic,
        ),
        [name, output, tail @ ..] => {
            let scene = if name == "--all" {
                None
            } else {
                Some(name.to_str().and_then(Scene::from_name).ok_or(USAGE)?)
            };
            (scene, PathBuf::from(output), parse_assets(tail, scene)?)
        }
        _ => return Err(USAGE.into()),
    };
    let settings_state = env::var_os("AURORA_HEADLESS_SETTINGS_STATE_FILE");
    let viewport = if scene == Some(Scene::SettingsInternetPeer) {
        if !matches!(&assets, Assets::Directory(_)) { return Err("Internet peer requires --fixture-dir".into()); }
        let dir = env::var_os("AURORA_HEADLESS_CAPTURE_LAYOUT_DIR").ok_or("Internet peer layout directory required")?;
        let state = env::var_os("AURORA_HEADLESS_INTERNET_PEER_STATE_FILE").ok_or("explicit anonymous Internet peer state required")?;
        let measured = CaptureViewport::read_internet_peer(Path::new(&dir), Path::new(&state))?;
        println!("verified measured scrolled anonymous Internet peer ROI only, DPR={}", measured.dpr());
        Some(measured)
    } else if scene == Some(Scene::SettingsDisplayColorEntry) {
        if !matches!(&assets, Assets::Directory(_)) {
            return Err("Display color entry requires --fixture-dir".into());
        }
        let dir = env::var_os("AURORA_HEADLESS_CAPTURE_LAYOUT_DIR")
            .ok_or("Display entry layout directory required")?;
        let state = env::var_os("AURORA_HEADLESS_DISPLAY_COLOR_STATE_FILE")
            .ok_or("explicit anonymous Display entry state required")?;
        let measured =
            CaptureViewport::read_display_color_entry(Path::new(&dir), Path::new(&state))?;
        println!(
            "verified measured Display parent color entry ROI only (not /colorsettings), DPR={}",
            measured.dpr()
        );
        Some(measured)
    } else {
        match env::var_os("AURORA_HEADLESS_CAPTURE_LAYOUT_DIR") {
            Some(dir) if matches!(&assets, Assets::Directory(_)) => {
                let mut measured = CaptureViewport::read_odin_layout_set(Path::new(&dir))?;
                if let Some(state) = &settings_state {
                    measured = measured.with_settings_state(Path::new(state))?;
                    println!("verified independent anonymous Settings observation document");
                }
                println!(
                    "verified four zh-CN layout sidecars, DPR={}",
                    measured.dpr()
                );
                Some(measured)
            }
            Some(_) => return Err("measured capture layout requires --fixture-dir".into()),
            None if settings_state.is_some() => {
                return Err("Settings state requires measured capture layout".into());
            }
            None => None,
        }
    };
    if detail_probe {
        if scene != Some(Scene::DetailChrome)
            || !matches!(&assets, Assets::Directory(_)) || viewport.is_none()
        {
            return Err("Detail footer probe requires detail-chrome --fixture-dir and measured layout directory".into());
        }
        gate = gate.with_detail_footer_probe();
        eprintln!("DIAGNOSTIC ONLY: same-frame Detail footer readback; Activity underlay state incomplete, not a parity pass. Omit --detail-footer-probe for retained result.");
    }
    // Do not leave a partial --all output directory or misleading Settings
    // PNG if the manifest fixture is missing the measured Internet body.
    if matches!(&assets, Assets::Directory(_)) {
        gate.validate_fixture_request(scene, viewport.as_ref())?;
    }
    if let Some(scene) = scene {
        write_frame(&gate, scene, &output, &assets, viewport.as_ref())?;
    } else {
        fs::create_dir(&output)?;
        for scene in Scene::ALL {
            write_frame(
                &gate,
                scene,
                &output.join(format!("{}.png", scene.name())),
                &assets,
                viewport.as_ref(),
            )?;
        }
    }
    Ok(())
}
