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

fn persist_with(record:&Receipt, mut read:impl FnMut()->io::Result<Option<Receipt>>,
    write:impl FnOnce(&Receipt)->io::Result<()>)->io::Result<()> {
    let before=read()?;
    if before.as_ref()==Some(record){return Ok(());}
    if read()?!=before{return Err(io::ErrorKind::WouldBlock.into());}
    write(record)?;
    if read()?.as_ref()!=Some(record){return Err(io::ErrorKind::InvalidData.into());}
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
    persist_with(record,||read(path),|new|{
        if !current(){return Err(io::ErrorKind::WouldBlock.into());}
        let json=serde_json::to_string_pretty(new).map_err(|_|io::ErrorKind::InvalidData)?;
        display_ergonomics::save_json_atomic_private(path,&json)
    })?;
    if !current(){return Err(io::ErrorKind::WouldBlock.into());}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    fn review()->ReviewUi {
        ReviewUi{scope:Scope{visit:1,wake:2,owner:4,login:5,viewport:egui::ViewportId::ROOT},
            generation:7,ticket:11,choice:ModeChoice::Auto,identity:[3;32],
            original:Mode{width:720,height:1280,mhz:120000},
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
        for invalid in [b"{".to_vec(), vec![b' '; LIMIT as usize + 1]] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(read(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }
    #[test]
    fn w52_internal_resolution_preference_conflict_or_wrong_readback_not_success() {
        let r=review();let record=confirmed(&r,&final_state(&r)).unwrap();
        let disk=RefCell::new(None);
        assert!(persist_with(&record,||Ok(disk.borrow().clone()),|_|Ok(())).is_err());
        assert!(persist_with(&record,||Ok(disk.borrow().clone()),|new|{
            *disk.borrow_mut()=Some(new.clone());Ok(())
        }).is_ok());
        let writes = std::cell::Cell::new(0);
        // An identical verified receipt is reused without repeating the write.
        assert!(persist_with(&record, || Ok(disk.borrow().clone()), |_| {
            writes.set(writes.get() + 1);
            Ok(())
        }).is_ok());
        assert_eq!(writes.get(), 0);
        let reads = std::cell::Cell::new(0);
        // The old disk value changes between verification reads.
        assert_eq!(persist_with(&record, || {
            reads.set(reads.get() + 1);
            Ok((reads.get() != 1).then(|| record.clone()))
        }, |_| {
            writes.set(writes.get() + 1);
            Ok(())
        }).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(writes.get(), 0);
        assert_eq!(disk.into_inner(),Some(record));
    }
}
