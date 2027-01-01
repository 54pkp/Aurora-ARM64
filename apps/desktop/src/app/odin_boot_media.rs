//! At boot udisks can mount the SD card after the launcher's first scan.
//! Follow only configured removable roots that were missing from that scan.
//! The worker never scans games, writes a library or selects a destination.
use local::{LocalState, odin_storage};
use std::{
    collections::{BTreeMap, BTreeSet}, fs::File, io::{self, Read, Write}, os::fd::AsRawFd,
    os::unix::net::UnixStream, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{Duration, Instant},
};

fn pending(s: &LocalState, root: &Path) -> bool {
    root.starts_with("/run/media") && root != Path::new("/run/media")
        && root.components().all(|c| matches!(c, std::path::Component::RootDir | std::path::Component::Normal(_)))
        && s.incomplete_scans.iter().any(|r| r == root)
        && !s.libraries.iter().any(|r| r == root)
}

fn missing_roots(s: &LocalState) -> BTreeSet<PathBuf> {
    s.incomplete_scans.iter().filter(|root| pending(s, root)).cloned().collect()
}

// Bound the mailbox to one observation per configured root. An unmount must
// retire unread evidence; the next mount supplies its own identity, not the
// first boot probe's identity. Repeated events for a live mount add no work.
struct Arrival<I> {
    id: I,
    present: bool,
    unread: bool,
}

struct Readiness<I> {
    generation: u64,
    epoch: u64,
    roots: BTreeSet<PathBuf>,
    arrivals: BTreeMap<PathBuf, Arrival<I>>,
}

impl<I: Clone + Eq> Readiness<I> {
    fn new() -> Self {
        Self { generation: 0, epoch: 0, roots: BTreeSet::new(), arrivals: BTreeMap::new() }
    }

    fn update(&mut self, generation: u64, roots: impl FnOnce() -> BTreeSet<PathBuf>) -> bool {
        // A delayed startup scan cannot overwrite a newer wake scan's scope.
        if generation <= self.generation { return false; }
        self.generation = generation;
        let roots = roots();
        if self.roots == roots { return false; }
        self.epoch = self.epoch.wrapping_add(1);
        self.arrivals.retain(|root, _| roots.contains(root));
        self.roots = roots;
        true
    }

    fn publish(&mut self, epoch: u64, observations: Vec<(PathBuf, Option<I>)>) -> bool {
        if self.epoch != epoch { return false; }
        let mut repaint = false;
        for (root, id) in observations {
            if self.roots.contains(&root) {
                repaint |= self.observe(root, id);
            }
        }
        repaint
    }

    fn observe(&mut self, root: PathBuf, id: Option<I>) -> bool {
        match id {
            Some(id) => {
                if let Some(previous) = self.arrivals.get_mut(&root) {
                    if previous.id == id {
                        let notify = !previous.present && previous.unread;
                        previous.present = true;
                        return notify;
                    }
                }
                self.arrivals.insert(root, Arrival { id, present: true, unread: true });
                true
            }
            None => {
                if let Some(previous) = self.arrivals.get_mut(&root) {
                    previous.present = false;
                }
                false
            }
        }
    }

    fn take(&mut self) -> Vec<(PathBuf, I)> {
        self.arrivals.iter_mut().filter_map(|(root, entry)| {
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
    // Every consumed root must finish its recheck, including those after
    // the first positive. An unavailable root is rearmed for a fresh worker
    // observation; the verified roots still request only one rescan together.
    let mut needed = false;
    for (root, id) in batch {
        needed |= still_missing(&root) && recheck(&root, &id);
    }
    needed
}

fn rescan_arrivals<I: Clone + Eq>(
    inbox: &Mutex<Readiness<I>>,
    mut still_missing: impl FnMut(&Path, u64) -> bool,
    mut recheck: impl FnMut(&Path, &I) -> bool,
) -> bool {
    let Ok(mut state) = inbox.lock() else { return false };
    let (epoch, generation, batch) = (state.epoch, state.generation, state.take());
    drop(state);
    rescan_needed(batch, |root| still_missing(root, generation), |root, id| {
        let verified = recheck(root, id);
        let Ok(mut state) = inbox.lock() else { return false };
        if state.epoch != epoch {
            return false;
        }
        let Some(current) = state.arrivals.get_mut(root) else { return false };
        if &current.id != id || !current.present || current.unread {
            // A newer mount or removal owns the mailbox now.
            return false;
        }
        if !verified {
            // Only a fresh, positive worker observation may retry this ID.
            current.present = false;
            current.unread = true;
        }
        verified
    })
}

pub(super) struct Watch {
    steam_root: PathBuf,
    deadline: Instant,
    inbox: Arc<Mutex<Readiness<odin_storage::LibraryId>>>,
    signal: Option<UnixStream>,
    retired: bool,
}

impl Watch {
    pub(super) fn start(s: &LocalState, ctx: &egui::Context, demo: bool) -> Option<Self> {
        if demo || client::store::preview_root().is_some() || !s.steam_root.is_absolute() {
            return None;
        }
        let mut watch = Self {
            steam_root: s.steam_root.clone(),
            deadline: Instant::now() + Duration::from_secs(90),
            inbox: Arc::new(Mutex::new(Readiness::new())),
            signal: None,
            retired: false,
        };
        // Empty first inventories still own a bounded subscription window.
        watch.observe_snapshot(s, ctx);
        Some(watch)
    }

    pub(super) fn observe_snapshot(&mut self, s: &LocalState, ctx: &egui::Context) {
        if self.retired { return; }
        let Ok(mut inbox) = self.inbox.lock() else { return };
        if s.scanned_volume_gen <= inbox.generation { return; }
        if self.steam_root != s.steam_root {
            self.retired = true;
            self.signal = None;
            return;
        }
        if Instant::now() >= self.deadline { return; }
        if !inbox.update(s.scanned_volume_gen, || missing_roots(s)) { return; }
        let needs_worker = !inbox.roots.is_empty();
        drop(inbox);
        if let Some(mut signal) = self.signal.as_ref() {
            // Nonblocking: a full socket already has an unread wake; the
            // worker always probes the latest root set after draining it.
            loop {
                match signal.write(&[1]) {
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    _ => break,
                }
            }
        } else if needs_worker {
            self.signal = self.spawn(ctx);
        }
    }

    fn spawn(&self, ctx: &egui::Context) -> Option<UnixStream> {
        let (signal, mut wake) = UnixStream::pair().ok()?;
        signal.set_nonblocking(true).ok()?;
        wake.set_nonblocking(true).ok()?;

        let ctx = ctx.clone();
        let output = Arc::downgrade(&self.inbox);
        let deadline = self.deadline;
        std::thread::Builder::new().name("odin-boot-media".into()).spawn(move || {
            // Subscribe before checking the paths to cover an already mounted card.
            let Ok(file) = File::open("/proc/self/mountinfo") else { return };
            let mut events = [
                libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLPRI, revents: 0 },
                libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            while Instant::now() < deadline {
                let Some(inbox) = output.upgrade() else { break };
                let (epoch, roots) = {
                    let Ok(inbox) = inbox.lock() else { break };
                    (inbox.epoch, inbox.roots.clone())
                };
                let observations = roots.into_iter().map(|root| {
                    let id = odin_storage::preview(&root, None).ok().map(|(id, _)| id)
                        .filter(|id| id.canonical_root() == root && id.mount_point().starts_with("/run/media"));
                    (root, id)
                }).collect();
                let repaint = {
                    let Ok(mut inbox) = inbox.lock() else { break };
                    inbox.publish(epoch, observations)
                };
                drop(inbox);
                if repaint {
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                let ms = deadline.saturating_duration_since(Instant::now()).as_millis();
                if ms == 0 { break; }
                // SAFETY: both pollfds refer to live descriptors for this call.
                let rc = unsafe { libc::poll(events.as_mut_ptr(), events.len() as libc::nfds_t, ms as i32) };
                if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if rc <= 0 || events[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    break;
                }
                if events[1].revents & libc::POLLIN != 0 {
                    let mut buf = [0; 128];
                    match wake.read(&mut buf) {
                        Ok(0) => break,
                        Err(err) if !matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => break,
                        _ => {}
                    }
                } else if events[0].revents & libc::POLLPRI == 0 {
                    break;
                }
            }
        }).ok()?;
        Some(signal)
    }

    pub(super) fn arrived(&self, s: &LocalState) -> bool {
        if self.retired || self.steam_root != s.steam_root { return false; }
        rescan_arrivals(
            &self.inbox,
            |root, generation| s.scanned_volume_gen < generation || pending(s, root),
            |root, id| id.root() == root && odin_storage::recheck(root, Some(id)).is_ok(),
        )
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
    fn empty_startup_then_new_missing_roots_survive_an_older_wake_overlap() {
        let mut inbox = Readiness::new();
        let card = PathBuf::from("/run/media/player/card");
        assert!(!inbox.update(1, BTreeSet::new));
        let startup = inbox.epoch;
        let mut later = LocalState::default();
        later.incomplete_scans.push(card.clone());
        assert!(inbox.update(3, || missing_roots(&later)));
        let wake = inbox.epoch;
        assert!(!inbox.update(2, BTreeSet::new));
        assert!(!inbox.publish(startup, vec![(card.clone(), Some(1))]));
        assert!(inbox.publish(wake, vec![(card.clone(), Some(2))]));
        assert!(rescan_needed(inbox.take(), |root| pending(&later, root), |root, id|
            root == card && *id == 2));
        assert!(!inbox.publish(wake, vec![(card.clone(), Some(2))]));
        assert!(inbox.take().is_empty());
    }

    #[test]
    fn restored_scope_requires_fresh_probe_after_complete_snapshot() {
        let mut inbox = Readiness::new();
        let card = PathBuf::from("/run/media/player/card");
        let roots = BTreeSet::from([card.clone()]);
        assert!(inbox.update(1, || roots.clone()));
        let old = inbox.epoch;
        assert!(inbox.publish(old, vec![(card.clone(), Some(1))]));
        assert!(inbox.update(2, BTreeSet::new));
        assert!(inbox.take().is_empty());
        assert!(inbox.update(3, || roots));
        assert!(!inbox.publish(old, vec![(card.clone(), Some(1))]));
        assert!(inbox.publish(inbox.epoch, vec![(card.clone(), Some(2))]));
        assert_eq!(inbox.take(), vec![(card, 2)]);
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

    #[test]
    fn failed_boot_recheck_rearms_only_after_fresh_availability() {
        let card = PathBuf::from("/run/media/player/card");
        let mut state = Readiness::new();
        assert!(state.update(1, || BTreeSet::from([card.clone()])));
        let epoch = state.epoch;
        assert!(state.publish(epoch, vec![(card.clone(), Some(7))]));
        let inbox = Mutex::new(state);
        assert!(!rescan_arrivals(&inbox, |_, _| true, |root, id| {
            assert_eq!((root, *id), (card.as_path(), 7));
            false
        }));
        assert!(!rescan_arrivals(&inbox, |_, _| true, |_, _| panic!("no new observation")));
        assert!(!inbox.lock().unwrap().publish(epoch, vec![(card.clone(), None)]));
        assert!(inbox.lock().unwrap().publish(epoch, vec![(card.clone(), Some(7))]));
        assert!(rescan_arrivals(&inbox, |_, _| true, |root, id| root == card && *id == 7));
        assert!(!inbox.lock().unwrap().publish(epoch, vec![(card, Some(7))]));
        assert!(!rescan_arrivals(&inbox, |_, _| true, |_, _| panic!("duplicate after success")));
    }

    #[test]
    fn boot_recheck_does_not_beat_newer_mount_evidence() {
        let card = PathBuf::from("/run/media/player/card");
        let mut state = Readiness::new();
        assert!(state.update(1, || BTreeSet::from([card.clone()])));
        let epoch = state.epoch;
        assert!(state.publish(epoch, vec![(card.clone(), Some(7))]));
        let inbox = Mutex::new(state);
        assert!(!rescan_arrivals(&inbox, |_, _| true, |root, id| {
            assert_eq!((root, *id), (card.as_path(), 7));
            assert!(inbox.lock().unwrap().publish(epoch, vec![(card.clone(), Some(8))]));
            true
        }));
        assert!(rescan_arrivals(&inbox, |_, _| true, |root, id| root == card && *id == 8));
        assert!(!rescan_arrivals(&inbox, |_, _| true, |_, _| panic!("already drained")));
    }

    #[test]
    fn ready_first_root_does_not_spend_a_later_roots_retry() {
        let first = PathBuf::from("/run/media/player/first");
        let later = PathBuf::from("/run/media/player/later");
        let mut initial = LocalState::default();
        initial.incomplete_scans.extend([first.clone(), later.clone()]);
        let mut state = Readiness::new();
        assert!(state.update(1, || missing_roots(&initial)));
        let old = state.epoch;
        assert!(state.publish(old, vec![(first.clone(), Some(1)), (later.clone(), Some(7))]));
        let inbox = Mutex::new(state);

        // The first root remains ready, but the later root has become
        // unavailable since the worker sampled it. One refresh serves first.
        let mut checked = Vec::new();
        assert!(rescan_arrivals(&inbox, |root, generation| {
            assert_eq!(generation, 1);
            pending(&initial, root)
        }, |root, id| {
            checked.push((root.to_path_buf(), *id));
            root == first
        }));
        assert!(!rescan_arrivals(&inbox, |_, _| true, |_, _| panic!("no fresh availability")));

        // First refresh adds only first. Late output from the old scope is
        // rejected, but the retained root can retry with fresh evidence.
        let mut after_first = LocalState::default();
        after_first.libraries.push(first.clone());
        after_first.incomplete_scans.push(later.clone());
        let next = {
            let mut state = inbox.lock().unwrap();
            assert!(state.update(2, || missing_roots(&after_first)));
            assert!(!state.update(1, || panic!("outdated inventory must not be read")));
            assert!(!state.publish(old, vec![(later.clone(), Some(7))]));
            let epoch = state.epoch;
            let _ = state.publish(epoch, vec![(first.clone(), Some(1)), (later.clone(), Some(7))]);
            epoch
        };
        assert!(rescan_arrivals(&inbox, |root, generation| {
            assert_eq!(generation, 2);
            pending(&after_first, root)
        }, |root, id| root == later && *id == 7), "fresh evidence for the later root must trigger one follow-up rescan");
        assert_eq!(checked, [(first, 1), (later.clone(), 7)]);

        // A repeat poll and a later scan with unchanged roots add no work.
        let mut state = inbox.lock().unwrap();
        assert!(!state.update(3, || missing_roots(&after_first)));
        assert!(!state.publish(next, vec![(later, Some(7))]));
        drop(state);
        assert!(!rescan_arrivals(&inbox, |_, _| true, |_, _| panic!("duplicate rescan")));
    }

    #[test]
    fn boot_batch_of_two_verified_roots_does_not_repeat_refresh() {
        let first = PathBuf::from("/run/media/player/first");
        let second = PathBuf::from("/run/media/player/second");
        let mut snapshot = LocalState::default();
        snapshot.incomplete_scans.extend([first.clone(), second.clone()]);
        let mut state = Readiness::new();
        assert!(state.update(1, || missing_roots(&snapshot)));
        let epoch = state.epoch;
        let observed = vec![(first.clone(), Some(1)), (second.clone(), Some(7))];
        assert!(state.publish(epoch, observed.clone()));
        let inbox = Mutex::new(state);
        assert!(rescan_arrivals(&inbox, |root, generation| {
            assert_eq!(generation, 1);
            pending(&snapshot, root)
        }, |root, id| (root == first && *id == 1) || (root == second && *id == 7)));
        assert!(!inbox.lock().unwrap().publish(epoch, observed));
        assert!(!rescan_arrivals(&inbox, |_, _| true, |_, _| panic!("both already covered")));
    }

    #[test]
    fn w53_remount_during_boot_recheck_does_not_spend_another_roots_arrival() {
        let first = PathBuf::from("/run/media/player/first");
        let later = PathBuf::from("/run/media/player/later");
        let mut snapshot = LocalState::default();
        snapshot.incomplete_scans.extend([first.clone(), later.clone()]);
        let mut initial = Readiness::new();
        assert!(initial.update(1, || missing_roots(&snapshot)));
        let epoch = initial.epoch;
        assert!(initial.publish(epoch, vec![(first.clone(), Some(7)), (later.clone(), Some(3))]));
        let inbox = Mutex::new(initial);
        let mut checked = Vec::new();

        // The worker reports a different mount while ROOT is verifying the
        // old one. The second root must still make this frame request a reload.
        assert!(rescan_arrivals(&inbox, |root, generation| {
            generation == 1 && pending(&snapshot, root)
        }, |root, id| {
            checked.push((root.to_path_buf(), *id));
            if root == first {
                assert!(inbox.lock().unwrap().publish(epoch, vec![(first.clone(), Some(8))]));
                false
            } else {
                root == later && *id == 3
            }
        }));
        assert_eq!(checked, [(first.clone(), 7), (later.clone(), 3)]);

        // Partial reload covers only later. Reject publication from its old
        // scope without spending the current first card's unread arrival.
        snapshot.libraries.push(later);
        let mut state = inbox.lock().unwrap();
        assert!(state.update(2, || missing_roots(&snapshot)));
        assert!(!state.publish(epoch, vec![(first.clone(), Some(7))]));
        drop(state);
        assert!(rescan_arrivals(&inbox, |root, generation| {
            generation == 2 && pending(&snapshot, root)
        }, |root, id| (root, *id) == (first.as_path(), 8)));
        assert!(!rescan_arrivals(&inbox, |_, _| true, |_, _| panic!("fresh observation already spent")));
    }
}
