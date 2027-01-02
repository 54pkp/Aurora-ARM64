//! Private explicit receipt; no startup reader or auto-apply path.
use super::*;
use serde::{Deserialize,Serialize};
use std::io::{self,Read};
use std::time::{Duration, Instant};
use std::sync::{
    Arc, Mutex, OnceLock, TryLockError,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};

const BASENAME:&str="internal_resolution.json";
const LIMIT:u64=4096;

#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    version:u8,
    output:[u8;32],
    choice:ModeChoice,
    confirmed:Mode,
    rotation:String,
}
// A dispatch/preview/timeout/cancel is not save authority. This is a new
// terminal generation, exact same output and target, only after explicit A.
pub(super) fn confirmed(r:&ReviewUi,s:&Readback)->Option<Receipt> {
    if r.decision!=Some(true) || r.preview_frame.is_none() || r.generation==0 || r.ticket==0
        || s.ticket!=Some(r.ticket) || s.generation==0 || s.generation==r.generation
        || s.phase!=Phase::Confirmed || s.remaining_ms!=0 || !s.ready()
        || s.identity!=Some(r.identity) || s.rotation!=r.rotation
        || s.current!=Some(r.target) || s.choice!=Some(r.choice)
        || s.target_for(r.choice)!=Some(r.target) {return None;}
    Some(Receipt{version:1,output:r.identity,choice:r.choice,confirmed:r.target,rotation:r.rotation.into()})
}

// A short paint lease matches the review's existing one-frame continuity
// fence. Leaving the view revokes it; an unpainted view cannot renew it.
#[derive(Clone)]
pub(super) struct PaintLease(Arc<AtomicU64>);
impl PaintLease {
    pub(super) fn covers(&self, frame: u64) -> bool {
        let painted = self.0.load(Ordering::Acquire);
        painted != 0 && frame.saturating_sub(painted - 1) <= 1
    }
    fn painted(&self, frame: u64) {
        self.0.store(frame.saturating_add(1), Ordering::Release);
    }
    fn revoke(&self) {
        self.0.store(0, Ordering::Release);
    }
}

#[derive(Clone)]
pub(super) struct PendingWrite {
    lease: PaintLease,
    completed: Arc<Mutex<Option<mpsc::Receiver<io::Result<()>>>>>,
}
impl PendingWrite {
    pub(super) fn spawn(
        frame: u64,
        write: impl FnOnce(PaintLease) -> io::Result<()> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let lease = PaintLease(Arc::new(AtomicU64::new(frame.saturating_add(1))));
        let worker_lease = lease.clone();
        let (send, recv) = mpsc::channel();
        std::thread::Builder::new().name("internal-resolution-receipt".into()).spawn(move || {
            let _ = send.send(write(worker_lease));
            wake();
        })?;
        Ok(Self { lease, completed: Arc::new(Mutex::new(Some(recv))) })
    }

    pub(super) fn painted(&self, frame: u64) -> bool {
        let covered = self.lease.covers(frame);
        if covered {
            self.lease.painted(frame);
        }
        covered
    }

    pub(super) fn revoke(&self) {
        self.lease.revoke();
    }

    pub(super) fn take_result(&self) -> Option<bool> {
        let mut inbox = match self.completed.try_lock() {
            Ok(inbox) => inbox,
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(_)) => return Some(false),
        };
        let saved = match inbox.as_ref()?.try_recv() {
            Ok(result) => result.is_ok(),
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => false,
        };
        *inbox = None;
        Some(saved)
    }
}

pub(super) const READ_WINDOW: Duration = Duration::from_secs(2);

impl Receipt {
    // Historical geometry only. Never return a live choice or a mode intent.
    pub(super) fn saved_panel(&self, identity: [u8; 32], rotation: &str) -> Option<PanelMode> {
        if self.version != 1 || self.output != identity || self.rotation != rotation
            || matches!(self.choice, ModeChoice::Override(size) if size != self.confirmed.into())
        {
            return None;
        }
        PanelMode::new(self.confirmed, rotation)
    }
}

#[derive(Clone)]
pub(super) struct PendingRead(Arc<OnceLock<Option<Receipt>>>);

impl PendingRead {
    pub(super) fn start(deadline: Instant, ctx: egui::Context) -> io::Result<Self> {
        Self::start_with(deadline, ctx, || read(&client::store::config_dir_for_read().join(BASENAME)))
    }

    #[cfg(test)]
    pub(super) fn at_path(deadline: Instant, ctx: egui::Context, path: std::path::PathBuf) -> io::Result<Self> {
        Self::start_with(deadline, ctx, move || read(&path))
    }

    fn start_with(deadline: Instant, ctx: egui::Context,
        load: impl FnOnce() -> io::Result<Option<Receipt>> + Send + 'static) -> io::Result<Self> {
        // A blocked filesystem must not accumulate threads when the page is
        // reopened or the guardian reconnects. There is no queued read.
        static READING: AtomicBool = AtomicBool::new(false);
        struct Flight;
        impl Drop for Flight {
            fn drop(&mut self) { READING.store(false, Ordering::Release); }
        }
        READING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        let flight = Flight;
        let viewport = ctx.viewport_id();
        let result = Arc::new(OnceLock::new());
        let inbox = result.clone();
        std::thread::Builder::new().name("internal-resolution-history".into()).spawn(move || {
            let record = if Instant::now() < deadline {
                load().ok().flatten()
            } else { None };
            let _ = inbox.set(if Instant::now() < deadline { record } else { None });
            drop(flight);
            ctx.request_repaint_of(viewport);
        })?;
        Ok(Self(result))
    }

    #[cfg(test)]
    pub(super) fn completed_fixture(record: Option<Receipt>) -> Self {
        let result = Arc::new(OnceLock::new());
        let _ = result.set(record);
        Self(result)
    }

    pub(super) fn result(&self) -> Option<&Option<Receipt>> { self.0.get() }
}

fn read(path:&std::path::Path)->io::Result<Option<Receipt>> {
    let meta=match std::fs::symlink_metadata(path) {
        Ok(m)=>m,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e),
    };
    if !meta.is_file() || meta.len()>LIMIT {return Err(io::ErrorKind::InvalidData.into());}
    let mut options=std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;options.custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK);}
    let file=options.open(path)?;
    if !file.metadata()?.is_file(){return Err(io::ErrorKind::InvalidData.into());}
    let mut bytes=Vec::new();file.take(LIMIT+1).read_to_end(&mut bytes)?;
    if bytes.len() as u64>LIMIT {return Err(io::ErrorKind::InvalidData.into());}
    serde_json::from_slice::<Receipt>(&bytes).map(Some).map_err(|_|io::ErrorKind::InvalidData.into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DiskState {
    Missing,
    Valid(Receipt),
    CorruptRegular {
        len: u64,
        modified: Option<std::time::SystemTime>,
        #[cfg(unix)]
        dev: u64,
        #[cfg(unix)]
        ino: u64,
        prefix: Vec<u8>,
    },
}

fn inspect(path: &std::path::Path) -> io::Result<DiskState> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(DiskState::Missing),
        Err(e) => return Err(e),
    };
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let fd_meta = file.metadata()?;
    if !fd_meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if fd_meta.len() <= LIMIT && bytes.len() as u64 <= LIMIT {
        if let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes) {
            return Ok(DiskState::Valid(receipt));
        }
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Ok(DiskState::CorruptRegular {
        len: fd_meta.len(),
        modified: fd_meta.modified().ok(),
        #[cfg(unix)]
        dev: fd_meta.dev(),
        #[cfg(unix)]
        ino: fd_meta.ino(),
        prefix: bytes,
    })
}

fn persist_with(
    record: &Receipt,
    mut inspect: impl FnMut() -> io::Result<DiskState>,
    write: impl FnOnce(&Receipt) -> io::Result<()>,
    verify: impl FnOnce() -> io::Result<Option<Receipt>>,
) -> io::Result<()> {
    let before = inspect()?;
    if matches!(&before, DiskState::Valid(existing) if existing == record) {
        return Ok(());
    }
    if inspect()? != before {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    write(record)?;
    if verify()?.as_ref() != Some(record) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

pub(super) fn persist(record:&Receipt,current:impl Fn()->bool)->io::Result<()> {
    if !current(){return Err(io::ErrorKind::WouldBlock.into());}
    static SERIAL:std::sync::Mutex<()>=std::sync::Mutex::new(());
    let _serial=SERIAL.lock().map_err(|_|io::Error::other("internal preference lock unavailable"))?;
    if !current(){return Err(io::ErrorKind::WouldBlock.into());}
    persist_at(record, &client::store::config_dir().join(BASENAME), current)
}

pub(super) fn persist_at(record: &Receipt, path: &std::path::Path, current: impl Fn() -> bool) -> io::Result<()> {
    persist_with(record, || inspect(path), |new| {
        if !current() { return Err(io::ErrorKind::WouldBlock.into()); }
        let json = serde_json::to_string_pretty(new).map_err(|_| io::ErrorKind::InvalidData)?;
        display_ergonomics::save_json_atomic_private(path, &json)
    }, || read(path))?;
    if !current() { return Err(io::ErrorKind::WouldBlock.into()); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    fn review()->ReviewUi {
        ReviewUi{scope:Scope{visit:1,wake:2,owner:4,login:5,viewport:egui::ViewportId::ROOT},
            generation:7,ticket:11,choice:ModeChoice::Auto,identity:[3;32],
            original:Mode{width:720,height:1280,mhz:120000},original_choice:None,
            target:Mode{width:1080,height:1920,mhz:120000},rotation:"90",last_frame:12,
            preview_frame:Some(10),keep_at:std::time::Instant::now(),decision:Some(true)}
    }
    fn final_state(r:&ReviewUi)->Readback {
        Readback{generation:8,connector:"DSI-1".into(),current:Some(r.target),rotation:"90".into(),
            identity:Some(r.identity),resolutions:vec![r.target.into()],preferred:Some(r.target.into()),
            choice:Some(r.choice),ticket:Some(r.ticket),phase:Phase::Confirmed,remaining_ms:0,detail:String::new()}
    }
    #[test]
    fn w52_internal_resolution_preference_only_exact_explicit_terminal_readback() {
        let r=review();let mut s=final_state(&r);
        assert!(confirmed(&r,&s).is_some());
        s.generation=7;assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.identity=Some([4;32]);assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.current.as_mut().unwrap().mhz=60000;assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.phase=Phase::Preview;assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.rotation="270".into();assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.preferred=Some(Resolution {width:1920,height:1080});
        assert!(confirmed(&r,&s).is_none());
        for unconfirmed in [
            ReviewUi { decision: Some(false), ..r },
            ReviewUi { decision: None, ..r },
            ReviewUi { preview_frame: None, ..r },
        ] {
            assert!(confirmed(&unconfirmed, &final_state(&r)).is_none());
        }
        for phase in [Phase::Reverted, Phase::Failed] {
            let mut reverted = final_state(&r);
            reverted.phase = phase;
            assert!(confirmed(&r, &reverted).is_none());
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(BASENAME);
        assert_eq!(read(&path).unwrap(), None);
        let record = confirmed(&r, &final_state(&r)).unwrap();
        persist_at(&record, &path, || true).unwrap();
        let actual = read(&path).unwrap().unwrap();
        assert_eq!(actual, record);
        assert_eq!(actual.saved_panel(r.identity, "90").unwrap().label(), "1920 × 1080 @ 120.000 Hz");
        assert!(actual.saved_panel([4; 32], "90").is_none());
        assert!(actual.saved_panel(r.identity, "270").is_none());
        let mut invalid = actual.clone();
        invalid.version += 1;
        assert!(invalid.saved_panel(r.identity, "90").is_none());
        invalid = actual.clone();
        invalid.choice = ModeChoice::Override(Resolution { width: 720, height: 1280 });
        assert!(invalid.saved_panel(r.identity, "90").is_none());
        invalid = actual;
        invalid.confirmed.mhz = 0;
        assert!(invalid.saved_panel(r.identity, "90").is_none());
        let mut unknown_value = serde_json::to_value(&record).unwrap();
        unknown_value.as_object_mut().unwrap().insert("unexpected".into(), serde_json::json!(true));
        let unknown_bytes = serde_json::to_vec(&unknown_value).unwrap();
        for invalid in [b"{".to_vec(), unknown_bytes, vec![b' '; LIMIT as usize + 1]] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(read(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
            persist_at(&record, &path, || true).unwrap();
            assert_eq!(read(&path).unwrap(), Some(record.clone()));
        }
    }
    #[test]
    fn w52_internal_resolution_preference_conflict_or_wrong_readback_not_success() {
        let r=review();let record=confirmed(&r,&final_state(&r)).unwrap();
        let disk=RefCell::new(None);
        let state_of = |d: &RefCell<Option<Receipt>>| {
            d.borrow().clone().map_or(DiskState::Missing, DiskState::Valid)
        };
        assert!(persist_with(&record,||Ok(state_of(&disk)),|_|Ok(()),||Ok(disk.borrow().clone())).is_err());
        assert!(persist_with(&record,||Ok(state_of(&disk)),|new|{
            *disk.borrow_mut()=Some(new.clone());Ok(())
        },||Ok(disk.borrow().clone())).is_ok());
        let writes = std::cell::Cell::new(0);
        // An identical verified receipt is reused without repeating the write.
        assert!(persist_with(&record, || Ok(state_of(&disk)), |_| {
            writes.set(writes.get() + 1);
            Ok(())
        }, || Ok(disk.borrow().clone())).is_ok());
        assert_eq!(writes.get(), 0);
        let reads = std::cell::Cell::new(0);
        // The old disk value changes between verification reads.
        assert_eq!(persist_with(&record, || {
            reads.set(reads.get() + 1);
            Ok(if reads.get() == 1 { DiskState::Missing } else { DiskState::Valid(record.clone()) })
        }, |_| {
            writes.set(writes.get() + 1);
            Ok(())
        }, || Ok(disk.borrow().clone())).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(writes.get(), 0);
        assert_eq!(disk.into_inner(),Some(record.clone()));

        // A corrupt regular file that changes between pre-write checks must
        // return WouldBlock without overwriting the concurrent writer.
        let directory = tempfile::tempdir().unwrap();
        let corrupt_path = directory.path().join(BASENAME);
        for (first, second) in [
            (b"{corrupt-v1".to_vec(), b"{corrupt-v2".to_vec()),
            (vec![b'a'; LIMIT as usize + 1], vec![b'b'; LIMIT as usize + 1]),
        ] {
            std::fs::write(&corrupt_path, &first).unwrap();
            let calls = std::cell::Cell::new(0);
            let mut wrote = false;
            let err = persist_with(
                &record,
                || {
                    let n = calls.get();
                    calls.set(n + 1);
                    if n == 1 {
                        std::fs::write(&corrupt_path, &second).unwrap();
                    }
                    inspect(&corrupt_path)
                },
                |_| {
                    wrote = true;
                    Ok(())
                },
                || read(&corrupt_path),
            ).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
            assert!(!wrote);
            assert_eq!(std::fs::read(&corrupt_path).unwrap(), second);
        }
    }

    #[test]
    fn w53_internal_resolution_preference_recovers_corrupt_regular_file_only() {
        let r = review();
        let record = confirmed(&r, &final_state(&r)).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(BASENAME);

        // (1) Corrupt JSON, unknown fields, and >4096B regular files are
        // strictly rejected by read() but atomically self-healed by persist_at().
        let mut unknown_value = serde_json::to_value(&record).unwrap();
        unknown_value.as_object_mut().unwrap().insert("unknown_extra".into(), serde_json::json!(1));
        let unknown_bytes = serde_json::to_vec(&unknown_value).unwrap();
        for corrupt in [
            b"{\"version\":1".to_vec(),
            unknown_bytes,
            vec![b'x'; LIMIT as usize + 16],
        ] {
            std::fs::write(&path, corrupt).unwrap();
            assert_eq!(read(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
            persist_at(&record, &path, || true).unwrap();
            assert_eq!(read(&path).unwrap(), Some(record.clone()));
        }

        // (2) Directory target is rejected without damaging its contents.
        let dir_path = directory.path().join("dir-internal-resolution.json");
        std::fs::create_dir(&dir_path).unwrap();
        let marker = dir_path.join("keep.txt");
        std::fs::write(&marker, b"untouched-dir").unwrap();
        assert_eq!(read(&dir_path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(persist_at(&record, &dir_path, || true).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(std::fs::symlink_metadata(&dir_path).unwrap().is_dir());
        assert_eq!(std::fs::read(&marker).unwrap(), b"untouched-dir");

        // (2b) Unix symlink target is rejected without modifying link or target.
        #[cfg(unix)]
        {
            let target = directory.path().join("symlink-target.json");
            std::fs::write(&target, b"untouched-target").unwrap();
            let link = directory.path().join("link-internal-resolution.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(read(&link).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert_eq!(persist_at(&record, &link, || true).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read(&target).unwrap(), b"untouched-target");
        }
    }

    #[test]
    fn m52f_cancelled_same_geometry_policy_does_not_overwrite_saved_preference() {
        let mut r = review();
        r.target = r.original;
        r.original_choice = Some(ModeChoice::Override(r.original.into()));
        r.choice = ModeChoice::Auto;
        let prior = ReviewUi { choice: r.original_choice.unwrap(), ..r };
        let old = confirmed(&prior, &final_state(&prior)).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(BASENAME);
        persist_at(&old, &path, || true).unwrap();
        let before = std::fs::read(&path).unwrap();

        r.decision = Some(false);
        let reverted = Readback { generation:r.generation, phase:Phase::Reverted,
            choice:r.original_choice, ..final_state(&r) };
        assert!(confirmed(&r, &reverted).is_none());
        assert!(confirmed(&r, &final_state(&r)).is_none(), "late Keep receipt cannot spend a Cancel");
        assert_eq!(std::fs::read(&path).unwrap(), before);

        r.decision = Some(true);
        let mut new_rate = final_state(&r);
        new_rate.current.as_mut().unwrap().mhz = 60_000;
        assert!(confirmed(&r, &new_rate).is_none(), "same geometry at other refresh is not the choice");
        assert_eq!(read(&path).unwrap(), Some(old));
        let fresh = confirmed(&r, &final_state(&r)).unwrap();
        persist_at(&fresh, &path, || true).unwrap();
        assert_eq!(read(&path).unwrap(), Some(fresh));
        assert_ne!(std::fs::read(&path).unwrap(), before);
    }


    #[test]
    fn m56i_internal_preference_retired_output_readback_cannot_replace_same_timing_policy() {
        let mut manual = review();
        manual.target = manual.original;
        manual.choice = ModeChoice::Override(manual.original.into());
        manual.original_choice = Some(ModeChoice::Auto);
        let prior = ReviewUi {
            choice: ModeChoice::Auto,
            ..manual
        };
        let prior_receipt = confirmed(&prior, &final_state(&prior)).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(BASENAME);
        persist_at(&prior_receipt, &path, || true).unwrap();
        let prior_bytes = std::fs::read(&path).unwrap();

        // A physically indistinguishable choice does not prove the previous
        // policy when the switch times out and its witness disappears.
        let rollback = Readback {
            generation: manual.generation,
            phase: Phase::Reverted,
            detail: "Internal preview timed out".into(),
            choice: Some(ModeChoice::Auto),
            ..final_state(&manual)
        };
        let cancelled = ReviewUi {
            decision: Some(false),
            ..manual
        };
        assert_eq!(
            terminal_review(&rollback, &manual, Some(manual.scope)),
            Some(TerminalReview::Reverted(RevertReason::TimedOut))
        );
        assert_eq!(
            terminal_review(
                &Readback {
                    detail: "Internal mode cancelled".into(),
                    ..rollback.clone()
                },
                &cancelled,
                Some(cancelled.scope)
            ),
            Some(TerminalReview::Reverted(RevertReason::Cancelled))
        );
        assert_eq!(
            terminal_review(
                &Readback {
                    choice: None,
                    ..rollback
                },
                &manual,
                Some(manual.scope)
            ),
            Some(TerminalReview::Unverified)
        );

        let kept = final_state(&manual);
        let record = confirmed(&manual, &kept).unwrap();
        let external = Readback {
            connector: "HDMI-A-1".into(),
            ..kept.clone()
        };
        let no_choice = Readback {
            choice: None,
            ..kept.clone()
        };
        let replaced = Readback {
            identity: Some([4; 32]),
            ..kept.clone()
        };
        for unverified in [&external, &no_choice, &replaced] {
            assert_eq!(
                terminal_review(unverified, &manual, Some(manual.scope)),
                Some(TerminalReview::Unverified)
            );
            assert_eq!(
                persist_at(&record, &path, || receipt_matches(
                    &manual,
                    kept.generation,
                    &record,
                    unverified
                ))
                .unwrap_err()
                .kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(std::fs::read(&path).unwrap(), prior_bytes);
        }
        assert!(confirmed(&cancelled, &kept).is_none());
        assert_ne!(record, prior_receipt);
        assert_eq!(read(&path).unwrap(), Some(prior_receipt));

        // After a new review, only its own terminal readback can save,
        // including when both choices have exactly the same timing.
        let mut fresh = manual;
        fresh.generation = kept.generation + 1;
        fresh.ticket += 1;
        let mut verified = final_state(&fresh);
        verified.generation = fresh.generation + 1;
        let next = confirmed(&fresh, &verified).unwrap();
        assert!(!receipt_matches(&fresh, verified.generation, &next, &kept));
        let late = Readback {
            generation: verified.generation,
            ..kept
        };
        assert!(!receipt_matches(&fresh, verified.generation, &next, &late));
        persist_at(&next, &path, || {
            receipt_matches(&fresh, verified.generation, &next, &verified)
        })
        .unwrap();
        assert_eq!(read(&path).unwrap(), Some(next));
        assert_ne!(std::fs::read(&path).unwrap(), prior_bytes);
    }
}
