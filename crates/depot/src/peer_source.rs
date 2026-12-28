//! Bounded receiver for an already-authorized managed install. No discovery,
//! locations, credentials or new wire codec. The provider is a per-job
//! capability; it may decline a chunk, but it cannot grant install permission.
use crate::{DepotJob, Error, Progress, Result, chunk};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, AtomicU32, Ordering}};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

const MAX_DEPOTS: usize = 1024;
const MAX_CANDIDATES: usize = 2048;
const MAX_WIRE: usize = 4 * 1024 * 1024;
const MAX_ATTEMPTS: u32 = 256;
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PeerChunkRequest {
    pub depot: u32,
    pub manifest_gid: u64,
    pub sha: [u8; 20],
    pub plain_size: u32,
    pub wire_size: u32,
}

impl PeerChunkRequest {
    pub(crate) fn for_chunk(depot: u32, gid: u64, c: &crate::manifest::Chunk) -> Option<Self> {
        if depot == 0 || gid == 0 || c.size == 0 || c.size as usize > chunk::MAX_CHUNK_SIZE
            || c.compressed == 0 || c.compressed as usize > MAX_WIRE { return None; }
        Some(Self { depot, manifest_gid: gid, sha: c.sha.as_slice().try_into().ok()?,
            plain_size: c.size, wire_size: c.compressed })
    }
}

/// Complete means receipt of one entire existing encrypted depot container,
/// not decoded content and not a stream prefix. Partial/oversize replies must
/// be declined. Never redirect or perform unapproved discovery for this API.
pub enum PeerReadResult { Unavailable, Complete(usize) }
pub type PeerRead<'a> = Pin<Box<dyn Future<Output = PeerReadResult> + Send + 'a>>;
pub trait PeerChunkSource: Send + Sync {
    /// Recheck the source's own grant and its local route; drop cancels the
    /// operation. The worker supplies a fixed, manifest-sized destination.
    fn read<'a>(&'a self, request: PeerChunkRequest, out: &'a mut [u8]) -> PeerRead<'a>;
}

#[derive(PartialEq, Eq)]
struct Scope {
    depots: BTreeMap<u32, u64>,
    candidates: BTreeSet<PeerChunkRequest>,
}
impl Scope {
    fn from_jobs(jobs: &[DepotJob]) -> Result<Self> {
        if jobs.is_empty() || jobs.len() > MAX_DEPOTS {
            return Err(Error::Format("invalid managed depot set".into()));
        }
        let mut depots = BTreeMap::new();
        let mut candidates = BTreeSet::new();
        let mut visited = 0;
        for job in jobs {
            let m = &job.manifest;
            if m.depot == 0 || m.depot != job.depot || m.gid == 0 || m.encrypted_names
                || job.key.len() != 32 || depots.insert(m.depot, m.gid).is_some() {
                return Err(Error::Format("unmatched managed depot manifest".into()));
            }
            if visited == MAX_CANDIDATES { continue; }
            for c in m.files.iter().filter(|f| !f.directory && f.link.is_none())
                .flat_map(|f| &f.chunks).take(MAX_CANDIDATES - visited) {
                visited += 1;
                if let Some(target) = PeerChunkRequest::for_chunk(m.depot, m.gid, c) {
                    candidates.insert(target);
                }
            }
        }
        Ok(Self { depots, candidates })
    }
}

struct Bound {
    scope: Scope,
    source: Box<dyn PeerChunkSource>,
    live: Box<dyn Fn() -> bool + Send + Sync>,
    used: AtomicBool,
    attempts: AtomicU32,
    permits: Semaphore,
}

#[derive(Default)]
pub struct PeerSlot(OnceLock<Option<Bound>>);
impl std::fmt::Debug for PeerSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("PeerSlot") }
}

pub(crate) struct Watch(tokio::task::JoinHandle<()>);
impl Drop for Watch { fn drop(&mut self) { self.0.abort(); } }

impl Progress {
    /// Bind once, before installation, using only the final jobs admitted by
    /// the owning CM worker after key/MRC and manifest identity validation.
    /// The job guard (not the peer's offer) must cover the active owner,
    /// epoch, worker/CM lease and entitlement. The actor must set cancel on
    /// revocation; returning false also latches cancellation locally.
    pub fn bind_peer_source(&self, jobs: &[DepotJob], source: Box<dyn PeerChunkSource>,
        live_job_guard: impl Fn() -> bool + Send + Sync + 'static) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) || !live_job_guard() {
            self.cancel.store(true, Ordering::Release);
            return Err(Error::Cancelled);
        }
        let bound = Bound { scope: Scope::from_jobs(jobs)?, source, live: Box::new(live_job_guard),
            used: AtomicBool::new(false), attempts: AtomicU32::new(0), permits: Semaphore::new(2) };
        self.peer_slot.0.set(Some(bound)).map_err(|_| Error::Format("managed source already sealed".into()))
    }

    pub(crate) fn check_job(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) { return Err(Error::Cancelled); }
        if self.peer_slot.0.get().and_then(Option::as_ref).is_some_and(|b| !(b.live)()) {
            self.cancel.store(true, Ordering::Release);
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub(crate) fn seal_peer(self: &Arc<Self>, jobs: &[DepotJob]) -> Result<Option<Watch>> {
        let Some(bound) = self.peer_slot.0.get_or_init(|| None).as_ref() else { return Ok(None); };
        self.check_job()?;
        if Scope::from_jobs(jobs)? != bound.scope || bound.used.swap(true, Ordering::AcqRel) {
            return Err(Error::Format("managed job changed or was already used".into()));
        }
        // The existing pinned commit code also observes the shared cancel bit.
        // Never detach a pending writer just because an admission expires.
        let weak = Arc::downgrade(self);
        Ok(Some(Watch(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let Some(progress) = weak.upgrade() else { break; };
                if progress.check_job().is_err() { break; }
            }
        }))))
    }

    pub(crate) async fn peer_packet<'a>(&'a self, request: PeerChunkRequest)
        -> Result<Option<(Vec<u8>, SemaphorePermit<'a>)>> {
        self.check_job()?;
        let Some(b) = self.peer_slot.0.get().and_then(Option::as_ref) else { return Ok(None); };
        if !b.used.load(Ordering::Acquire) || !b.scope.candidates.contains(&request) {
            return Ok(None);
        }
        let Ok(permit) = b.permits.try_acquire() else { return Ok(None); };
        if b.attempts.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
            |n| (n < MAX_ATTEMPTS).then_some(n.saturating_add(1))).is_err() { return Ok(None); }
        let mut bytes = vec![0; request.wire_size as usize];
        let response = {
            let read = tokio::time::timeout(TIMEOUT, b.source.read(request, &mut bytes));
            tokio::pin!(read);
            loop {
                self.check_job()?;
                if self.paused.load(Ordering::Acquire) { return Ok(None); }
                tokio::select! {
                    response = &mut read => break response,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => (),
                }
            }
        };
        if let Err(stop) = self.check_job() {
            // Late completed wire bytes cost bandwidth, never verified credit.
            if let Ok(PeerReadResult::Complete(n)) = response {
                if n <= bytes.len() { self.credit_response(n as u64, request.wire_size.into(), false); }
            }
            return Err(stop);
        }
        match response {
            Ok(PeerReadResult::Complete(n)) if n <= bytes.len() => {
                bytes.truncate(n);
                Ok(Some((bytes, permit)))
            }
            Ok(_) => { self.peer_refusals.fetch_add(1, Ordering::Relaxed); Ok(None) }
            Err(_) => { self.peer_timeouts.fetch_add(1, Ordering::Relaxed); Ok(None) }
        }
    }
}
