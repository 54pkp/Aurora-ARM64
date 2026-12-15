//! At boot udisks can mount the SD card after the launcher's first scan.
//! Follow only configured removable roots that were missing from that scan.
//! The worker never scans games, writes a library or selects a destination.
use local::{LocalState, odin_storage};
use std::{fs::File, os::fd::AsRawFd, path::{Path, PathBuf}, sync::mpsc, time::{Duration, Instant}};

fn pending(s: &LocalState, root: &Path) -> bool {
    root.starts_with("/run/media") && root != Path::new("/run/media")
        && root.components().all(|c| matches!(c, std::path::Component::RootDir | std::path::Component::Normal(_)))
        && s.incomplete_scans.iter().any(|r| r == root)
        && !s.libraries.iter().any(|r| r == root)
}

pub(super) struct Watch(mpsc::Receiver<odin_storage::LibraryId>);

impl Watch {
    pub(super) fn start(s: &LocalState, ctx: &egui::Context, demo: bool) -> Option<Self> {
        if demo || client::store::preview_root().is_some() || !s.steam_root.is_absolute() {
            return None;
        }
        let mut missing: Vec<PathBuf> = s.incomplete_scans.iter().filter(|r| pending(s, r)).cloned().collect();
        if missing.is_empty() { return None; }
        let ctx = ctx.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("odin-boot-media".into()).spawn(move || {
            // Subscribe before checking the paths to cover an already mounted card.
            let Ok(file) = File::open("/proc/self/mountinfo") else { return };
            let deadline = Instant::now() + Duration::from_secs(90);
            let mut event = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
            loop {
                missing.retain(|root| {
                    let Ok((id, _)) = odin_storage::preview(root, None) else { return true };
                    if id.canonical_root() != root || !id.mount_point().starts_with("/run/media") {
                        return true;
                    }
                    if tx.send(id).is_ok() {
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                    }
                    false
                });
                let ms = deadline.saturating_duration_since(Instant::now()).as_millis();
                if missing.is_empty() || ms == 0 { break; }
                // SAFETY: one initialized pollfd backed by the still-open file.
                let rc = unsafe { libc::poll(&mut event, 1, ms as i32) };
                if rc <= 0 || event.revents & libc::POLLPRI == 0 { break; }
            }
        }).ok()?;
        Some(Self(rx))
    }

    pub(super) fn arrived(&self, s: &LocalState) -> bool {
        self.0.try_iter().any(|id| pending(s, id.root())
            && odin_storage::recheck(id.root(), Some(&id)).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_missing_configured_cards_can_trigger_a_boot_rescan() {
        let mut s = LocalState::default();
        let card = Path::new("/run/media/player/card");
        assert!(!pending(&s, card));
        for path in ["/run/media", "/run/media2/card", "/run/media/../tmp", "/home/player", "relative"] {
            s.incomplete_scans.push(path.into());
            assert!(!pending(&s, Path::new(path)));
        }
        s.incomplete_scans.push(card.into());
        assert!(pending(&s, card));
        s.libraries.push(card.into());
        assert!(!pending(&s, card));
    }
}
