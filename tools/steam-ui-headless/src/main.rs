use aurora_steam_ui_headless::RenderOnly;
use std::{env, error::Error, fs::OpenOptions, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let gate = RenderOnly::from_flag(env::var_os("AURORA_HEADLESS_RENDER_ONLY").as_deref())?;
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .map(PathBuf::from)
        .ok_or("usage: aurora-steam-ui-headless OUTPUT.png (fresh file)")?;
    if args.next().is_some() {
        return Err("expected exactly one output path".into());
    }
    let frame = gate.capture_home_footer_wash()?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    frame.write_png(file)?;
    println!("home-footer-wash: 1920x1080 => {}", path.display());
    Ok(())
}
