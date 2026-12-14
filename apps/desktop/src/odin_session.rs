//! A native Wayland viewport is required in the dedicated session. Merely
//! having WAYLAND_DISPLAY in the environment doesn't prove which backend won.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(super) fn verify_window(cc: &eframe::CreationContext<'_>) -> Result<(), std::io::Error> {
    if std::env::var_os("AURORA_ODIN_SESSION").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return Ok(());
    }
    if !matches!(cc.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Wayland(_))) {
        return Err(std::io::Error::other("Aurora requires a native Wayland window in this session"));
    }
    eprintln!("Aurora: native Wayland viewport confirmed");
    Ok(())
}
