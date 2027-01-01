//! At boot udisks can mount the SD card after the launcher's first scan.
//! Follow only configured removable roots that were missing from that scan.
//! The worker never scans games, writes a library or selects a destination.
use local::{LocalState, odin_storage};
use std::{
    collections::{BTreeMap, BTreeSet}, fs::File, os::fd::AsRawFd, path::{Path, PathBuf},
    sync::{Arc, Mutex}, time::{Duration, Instant},
};

fn pending(s: &LocalState, root: &Path) -> bool {
    root.starts_with("/run/media") && root != Path::new("/run/media")
        && root.components().all(|c| matches!(c, std::path::Component::RootDir | std::path::Component::Normal(_)))
        && s.incomplete_scans.iter().any(|r| r == root)
        && !s.libraries.iter().any(|r| r == root)
}

// Bound the mailbox to one observation per configured root. An unmount must
// retire unread evidence; the next mount supplies its own identity, not the
// first boot probe's identity. Repeated events for a live mount add no work.
struct Arrival<I> {
    id: I,
    present: bool,
    unread: bool,
}

struct Readiness<I>(BTreeMap<PathBuf, Arrival<I>>);

impl<I: Clone + Eq> Readiness<I> {
    fn new() -> Self { Self(BTreeMap::new()) }

    fn observe(&mut self, root: PathBuf, id: Option<I>) -> bool {
        match id {
            Some(id) => {
                if let Some(previous) = self.0.get_mut(&root) {
                    if previous.id == id {
                        let notify = !previous.present && previous.unread;
                        previous.present = true;
                        return notify;
                    }
                }
                self.0.insert(root, Arrival { id, present: true, unread: true });
                true
            }
            None => {
                if let Some(previous) = self.0.get_mut(&root) {
                    previous.present = false;
                }
                false
            }
        }
    }

    fn take(&mut self) -> Vec<(PathBuf, I)> {
        self.0.iter_mut().filter_map(|(root, entry)| {
            (entry.present && std::mem::take(&mut entry.unread))
                .then(|| (root.clone(), entry.id.clone()))
        }).collect()
    }
}

fn rescan_needed<I>(
    batch: Vec<(PathBuf, I)>,
    mut still_missing: impl FnMut(&Path) -> bool,
    mut recheck: impl FnMut(&Path, &I) -> bool,
) -> bool {
    // The whole mount-event batch was consumed together; one rescan covers
    // every currently verified root, so only one positive witness is needed.
    batch.into_iter().any(|(root, id)| still_missing(&root) && recheck(&root, &id))
}

pub(super) struct Watch(Arc<Mutex<Readiness<odin_storage::LibraryId>>>);

impl Watch {
    pub(super) fn start(s: &LocalState, ctx: &egui::Context, demo: bool) -> Option<Self> {
        if demo || client::store::preview_root().is_some() || !s.steam_root.is_absolute() {
            return None;
        }
        let missing: BTreeSet<PathBuf> = s.incomplete_scans.iter().filter(|r| pending(s, r)).cloned().collect();
        if missing.is_empty() { return None; }
        let ctx = ctx.clone();
        let inbox = Arc::new(Mutex::new(Readiness::new()));
        let output = Arc::downgrade(&inbox);
        std::thread::Builder::new().name("odin-boot-media".into()).spawn(move || {
            // Subscribe before checking the paths to cover an already mounted card.
            let Ok(file) = File::open("/proc/self/mountinfo") else { return };
            let deadline = Instant::now() + Duration::from_secs(90);
            let mut event = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
            loop {
                let Some(inbox) = output.upgrade() else { break };
                let observations: Vec<_> = missing.iter().map(|root| {
                    let id = odin_storage::preview(root, None).ok().map(|(id, _)| id)
                        .filter(|id| id.canonical_root() == root && id.mount_point().starts_with("/run/media"));
                    (root.clone(), id)
                }).collect();
                let repaint = {
                    let Ok(mut inbox) = inbox.lock() else { break };
                    let mut repaint = false;
                    for (root, id) in observations {
                        repaint |= inbox.observe(root, id);
                    }
                    repaint
                };
                drop(inbox);
                if repaint {
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                let ms = deadline.saturating_duration_since(Instant::now()).as_millis();
                if ms == 0 { break; }
                // SAFETY: one initialized pollfd backed by the still-open file.
                let rc = unsafe { libc::poll(&mut event, 1, ms as i32) };
                if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    if Instant::now() >= deadline { break; }
                    continue;
                }
                if rc <= 0 || event.revents & libc::POLLPRI == 0 { break; }
            }
        }).ok()?;
        Some(Self(inbox))
    }

    pub(super) fn arrived(&self, s: &LocalState) -> bool {
        let Ok(mut inbox) = self.0.lock() else { return false };
        let batch = inbox.take();
        drop(inbox);
        rescan_needed(batch, |root| pending(s, root), |root, id|
            id.root() == root && odin_storage::recheck(root, Some(id)).is_ok())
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

    #[test]
    fn mounts_from_one_poll_need_only_one_rescan() {
        let mut inbox = Readiness::new();
        let first = PathBuf::from("/run/media/player/first");
        let second = PathBuf::from("/run/media/player/second");
        assert!(inbox.observe(first.clone(), Some(1)));
        assert!(inbox.observe(second.clone(), Some(7)));
        assert!(!inbox.observe(first.clone(), Some(1)));
        let batch = inbox.take();
        assert_eq!(batch, vec![(first.clone(), 1), (second.clone(), 7)]);
        let mut probed = Vec::new();
        assert!(rescan_needed(batch, |_| true, |root, id| {
            probed.push(*id);
            root == second && *id == 7
        }));
        assert_eq!(probed, [1, 7]);
        assert!(!inbox.observe(second, Some(7)));
        assert!(!rescan_needed(inbox.take(), |_| true, |_, _| panic!("duplicate probe")));
    }

    #[test]
    fn rejected_old_mount_does_not_hide_the_remount() {
        let mut inbox = Readiness::new();
        let card = PathBuf::from("/run/media/player/card");
        assert!(inbox.observe(card.clone(), Some(1)));
        assert!(!rescan_needed(inbox.take(), |_| true, |_, id| {
            assert_eq!(*id, 1);
            false
        }));
        assert!(inbox.observe(card.clone(), Some(2)));
        assert!(rescan_needed(inbox.take(), |root| root == card, |_, id| *id == 2));
        assert!(!inbox.observe(card, Some(2)));
    }

    #[test]
    fn unplug_and_newer_inventory_retire_pending_evidence() {
        let mut inbox = Readiness::new();
        let card = PathBuf::from("/run/media/player/card");
        assert!(inbox.observe(card.clone(), Some(1)));
        assert!(!inbox.observe(card.clone(), None));
        assert!(inbox.take().is_empty());
        assert!(inbox.observe(card.clone(), Some(2)));
        assert!(inbox.observe(card.clone(), Some(3)));
        let batch = inbox.take();
        assert_eq!(batch, vec![(card.clone(), 3)]);
        assert!(!rescan_needed(batch, |_| false, |_, _| panic!("root no longer pending")));
        assert!(!inbox.observe(card, Some(3)));
        assert!(inbox.take().is_empty());
    }
}
