use aurora_steam_ui_headless::{RenderOnly, Scene};
use std::{env, error::Error, fs::OpenOptions, path::PathBuf};

const USAGE: &str = "usage: aurora-steam-ui-headless [home-chrome|home-header|home-footer|home-footer-wash|home-search|home-status|home-lower-tabs|home-recents|home-recents-tail|library-chrome|detail-chrome|settings-chrome] OUTPUT.png (fresh file)";

fn main() -> Result<(), Box<dyn Error>> {
    let gate = RenderOnly::from_flag(env::var_os("AURORA_HEADLESS_RENDER_ONLY").as_deref())?;
    let mut args = env::args_os().skip(1);
    let first = args.next().ok_or(USAGE)?;
    let (scene, path) = match args.next() {
        Some(path) if args.next().is_none() => (
            first.to_str().and_then(Scene::from_name).ok_or(USAGE)?,
            PathBuf::from(path),
        ),
        None => (Scene::HomeFooterWash, PathBuf::from(first)),
        _ => return Err(USAGE.into()),
    };
    let frame = gate.capture(scene)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    frame.write_png(file)?;
    println!("{}: 1920x1080 => {}", scene.name(), path.display());
    Ok(())
}
